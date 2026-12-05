//! A browser a host lends `webfetch`, which renders a page whose fetched HTML held little
//! readable text, so the page's scripts can write what it says.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use url::Url;
use workcell_net::{PrivateAllowlist, UrlPolicy};

/// The page a fetch ended at, to load under the network rules the fetch ran under.
#[derive(Clone, Debug)]
pub struct RenderRequest {
    pub url: Url,
    /// With `allowlist`, the rule every request the page makes must pass, documents, redirects
    /// and subresources alike, as [`PrivateAllowlist::check_hop`] checks a hop.
    pub policy: UrlPolicy,
    pub allowlist: Arc<PrivateAllowlist>,
    /// The most the render may take, load and settle included.
    pub timeout: Duration,
    pub cancellation: CancellationToken,
}

/// A page's HTML once its scripts ran.
#[derive(Clone, Debug)]
pub struct RenderedPage {
    /// Where the page ended up.
    pub url: Url,
    pub html: String,
    /// Whether `html` stops short of the page.
    pub truncated: bool,
}

#[derive(Clone, Debug, thiserror::Error)]
#[error("{0}")]
pub struct RenderError(pub String);

#[async_trait]
pub trait PageRenderer: Send + Sync {
    async fn render(&self, request: RenderRequest) -> Result<RenderedPage, RenderError>;
}
