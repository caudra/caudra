//! Reads a URL as a tab would: from a response the tab already has where it can, which keeps its
//! cookies, `localhost` and auth for free, else through the tab's own network stack.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use crate::tabs::Browser;

const READ_CHUNK: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub(crate) enum FetchError {
    #[error("the resource is too large")]
    TooLarge,
    #[error("could not load the resource: {0}")]
    Failed(String),
}

/// A response body and the type it declared.
pub(crate) type Fetched = (Vec<u8>, Option<String>);

/// A response stream of a tab, closed when dropped, so a read a deadline cuts short frees it too.
struct Stream<'a> {
    browser: &'a Browser,
    tab: &'a str,
    handle: &'a str,
}

impl Drop for Stream<'_> {
    fn drop(&mut self) {
        if let Ok(session) = self.browser.session_of(self.tab) {
            self.browser
                .cdp
                .notify("IO.close", json!({ "handle": self.handle }), Some(&session));
        }
    }
}

impl Browser {
    /// `url` as tab `tab` loads it, refused past `max` bytes.
    pub(crate) async fn fetch_as_tab(
        &self,
        tab: &str,
        url: &str,
        max: usize,
    ) -> Result<Fetched, FetchError> {
        let (body, declared) = match self.cached_response(tab, url).await {
            Some(found) => found,
            None => self.load_as_tab(tab, url, max).await?,
        };
        match body.len() > max {
            true => Err(FetchError::TooLarge),
            false => Ok((body, declared)),
        }
    }

    /// `url` as tab `tab` already received it, without asking the server again, or `None` past
    /// `max` bytes.
    pub(crate) async fn received_by_tab(
        &self,
        tab: &str,
        url: &str,
        max: usize,
    ) -> Option<Fetched> {
        self.cached_response(tab, url)
            .await
            .filter(|(body, _)| body.len() <= max)
    }

    async fn tab_call(&self, tab: &str, method: &str, params: Value) -> Result<Value, FetchError> {
        let session = self
            .session_of(tab)
            .map_err(|error| FetchError::Failed(error.to_string()))?;
        self.cdp
            .call(method, params, Some(&session))
            .await
            .map_err(|error| FetchError::Failed(error.to_string()))
    }

    async fn cached_response(&self, tab: &str, url: &str) -> Option<Fetched> {
        let loaded = self.loaded(tab, url)?;
        let reply = self
            .tab_call(
                tab,
                "Network.getResponseBody",
                json!({ "requestId": loaded.request }),
            )
            .await
            .ok()?;
        let body = reply["body"].as_str().unwrap_or_default();
        let bytes = match reply["base64Encoded"].as_bool().unwrap_or(false) {
            true => STANDARD.decode(body).ok()?,
            false => body.as_bytes().to_vec(),
        };
        (!bytes.is_empty()).then_some((bytes, loaded.mime))
    }

    /// `url` through the tab's network stack, where no request pauses, so the tab's policy is
    /// asked first.
    async fn load_as_tab(&self, tab: &str, url: &str, max: usize) -> Result<Fetched, FetchError> {
        if let Some(reason) = self.refusal(tab, url) {
            return Err(FetchError::Failed(reason));
        }
        let frame = self
            .target_of(tab)
            .map_err(|error| FetchError::Failed(error.to_string()))?;
        let reply = self
            .tab_call(
                tab,
                "Network.loadNetworkResource",
                json!({ "frameId": frame, "url": url, "options": { "disableCache": false, "includeCredentials": true } }),
            )
            .await?;
        let resource = &reply["resource"];
        let stream = resource["stream"].as_str().map(|handle| Stream {
            browser: self,
            tab,
            handle,
        });
        let status = resource["httpStatusCode"].as_u64();
        if !resource["success"].as_bool().unwrap_or(false)
            || status.is_some_and(|status| !(200..300).contains(&status))
        {
            let why = resource["netErrorName"]
                .as_str()
                .map(str::to_owned)
                .or(status.map(|status| status.to_string()))
                .unwrap_or_default();
            return Err(FetchError::Failed(why));
        }
        let declared = resource["headers"].as_object().and_then(|headers| {
            headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .and_then(|(_, value)| value.as_str())
                .map(str::to_owned)
        });
        let body = match &stream {
            Some(stream) => self.read_stream(stream, max).await?,
            None => Vec::new(),
        };
        Ok((body, declared))
    }

    async fn read_stream(&self, stream: &Stream<'_>, max: usize) -> Result<Vec<u8>, FetchError> {
        let mut body = Vec::new();
        loop {
            let chunk = self
                .tab_call(
                    stream.tab,
                    "IO.read",
                    json!({ "handle": stream.handle, "size": READ_CHUNK }),
                )
                .await?;
            let data = chunk["data"].as_str().unwrap_or_default();
            match chunk["base64Encoded"].as_bool().unwrap_or(false) {
                true => body.extend(
                    STANDARD
                        .decode(data)
                        .map_err(|error| FetchError::Failed(error.to_string()))?,
                ),
                false => body.extend_from_slice(data.as_bytes()),
            }
            if body.len() > max {
                return Err(FetchError::TooLarge);
            }
            if chunk["eof"].as_bool().unwrap_or(true) {
                return Ok(body);
            }
        }
    }
}
