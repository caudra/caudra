//! The second look a low-signal HTML page gets: rendered in the host's browser, then extracted
//! as the fetch extracts a page.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;
use workcell_net::PrivateAllowlist;

use super::content::{self, FormattedContent};
use super::input::NormalizedWebfetchInput;
use super::{MAX_RESPONSE_BYTES, WebfetchError};
use crate::renderer::{PageRenderer, RenderRequest};

/// The most a render takes, within what is left of the fetch's own deadline.
const RENDER_TIMEOUT: Duration = Duration::from_secs(20);
const HTML_TYPE: &str = "text/html";

pub(super) struct Rendered {
    pub content: FormattedContent,
    pub url: Url,
    pub truncated: bool,
}

/// What page `url` says once `renderer` rendered it, under the policy the fetch ran under, when
/// that reads better than `fetched`: unless it is low-signal too and shorter. `None` when the
/// render fails, runs out of time or reads worse. Only cancellation is an error.
pub(super) async fn better(
    renderer: &dyn PageRenderer,
    url: Url,
    allowlist: Arc<PrivateAllowlist>,
    fetched: &FormattedContent,
    input: &NormalizedWebfetchInput,
    cancellation: &CancellationToken,
    deadline: Instant,
) -> Result<Option<Rendered>, WebfetchError> {
    let timeout = RENDER_TIMEOUT.min(deadline.saturating_duration_since(Instant::now()));
    if timeout.is_zero() {
        return Ok(None);
    }
    let request = RenderRequest {
        url,
        policy: input.policy,
        allowlist,
        timeout,
        cancellation: cancellation.clone(),
    };
    let page = tokio::select! {
        biased;
        () = cancellation.cancelled() => return Err(WebfetchError::Aborted),
        page = time::timeout(timeout, renderer.render(request)) => page,
    };
    let Ok(Ok(mut page)) = page else {
        return Ok(None);
    };
    let truncated = page.truncated || page.html.len() > MAX_RESPONSE_BYTES;
    page.html
        .truncate(page.html.floor_char_boundary(MAX_RESPONSE_BYTES));
    let content = match content::format(
        page.html,
        input.format,
        Some(HTML_TYPE),
        page.url.as_str(),
        cancellation.clone(),
        deadline,
        input.timeout_seconds,
    )
    .await
    {
        Ok(content) => content,
        Err(WebfetchError::Aborted) => return Err(WebfetchError::Aborted),
        Err(_) => return Ok(None),
    };
    let worse =
        content.extraction_low_signal == Some(true) && content.output.len() < fetched.output.len();
    Ok((!worse).then_some(Rendered {
        content,
        url: page.url,
        truncated,
    }))
}
