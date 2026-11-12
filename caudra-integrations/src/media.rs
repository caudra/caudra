//! Images and video that a service's markdown links to, fetched by the
//! server so the browser never calls the service.

use url::Url;

use crate::IntegrationError;
use crate::connection::Connection;
use crate::model::RepoRef;

/// Where to fetch one media link from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRequest {
    pub url: Url,
    /// Whether the connection's credential goes with the request. Only ever
    /// toward the connection's own host, never to a redirect target.
    pub credentialed: bool,
}

pub trait Media: Send + Sync {
    /// How to fetch `url`, found in markdown of `repo`, rewritten where the
    /// service serves the bytes elsewhere. `None` when `url` is not media
    /// the service hosts.
    fn media_request(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        url: &Url,
    ) -> Result<Option<MediaRequest>, IntegrationError>;
}
