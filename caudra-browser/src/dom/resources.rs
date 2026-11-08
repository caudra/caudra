//! A DOM viewer's resource proxy. The sanitizer numbers every URL the copy may load under the
//! viewer's capability, and the proxy fetches each one as the tab would: from a response the tab
//! already has where it can, else through the tab's own network stack, cookies included.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use url::Url;

use super::css;
use super::recorder::CALL_FUNCTION_ON;
use crate::tabs::Browser;

/// The largest response the proxy hands the copy.
pub const MAX_RESOURCE_BYTES: usize = 32 * 1024 * 1024;
/// URLs one capability numbers before it refuses more, so a page cannot grow its table forever.
const MAX_RESOURCES: usize = 50_000;
const READ_CHUNK: usize = 1 << 20;
const BLOB_SCHEME: &str = "blob:";
const OCTET_STREAM: &str = "application/octet-stream";
const CSS_TYPE: &str = "text/css";
const PLAIN_TEXT: &str = "text/plain";
const DATA_IMAGES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/jpg",
    "image/gif",
    "image/webp",
    "image/avif",
    "image/bmp",
    "image/svg+xml",
    "image/x-icon",
    "image/vnd.microsoft.icon",
];
const FONT_TYPES: &[&str] = &[
    "application/font-woff",
    "application/font-woff2",
    "application/x-font-woff",
    "application/x-font-ttf",
    "application/x-font-otf",
    "application/vnd.ms-fontobject",
    OCTET_STREAM,
];
/// Type prefixes the proxy serves as declared. Everything else goes out as [`OCTET_STREAM`].
const SERVED_PREFIXES: &[&str] = &["font/", "video/", "audio/"];
const EXTENSIONS: &[(&str, &str)] = &[
    ("woff2", "font/woff2"),
    ("woff", "font/woff"),
    ("ttf", "font/ttf"),
    ("otf", "font/otf"),
    ("svg", "image/svg+xml"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("ico", "image/x-icon"),
    ("css", CSS_TYPE),
    ("webm", "video/webm"),
    ("mp4", "video/mp4"),
    ("mp3", "audio/mpeg"),
];
/// Reads a `blob:` URL inside the page's recorder world, which shares the page's origin.
const READ_BLOB: &str = "async function (url, max) { const blob = await (await fetch(url)).blob(); if (blob.size > max) return { tooLarge: true }; const bytes = new Uint8Array(await blob.arrayBuffer()); let text = ''; for (let at = 0; at < bytes.length; at += 32768) text += String.fromCharCode.apply(null, bytes.subarray(at, at + 32768)); return { type: blob.type, data: btoa(text) }; }";
const NO_RECORDER: &str = "the page's recorder is not running";

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ResourceError {
    #[error("no such resource")]
    Unknown,
    #[error("the resource is larger than {MAX_RESOURCE_BYTES} bytes")]
    TooLarge,
    #[error("could not load the resource: {0}")]
    Failed(String),
}

pub struct Resource {
    pub body: Vec<u8>,
    pub content_type: String,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Entries {
    urls: Vec<String>,
    ids: HashMap<String, u32>,
}

impl Entries {
    fn id(&mut self, url: &str) -> Option<u32> {
        if let Some(id) = self.ids.get(url) {
            return Some(*id);
        }
        if self.urls.len() >= MAX_RESOURCES {
            return None;
        }
        let id = u32::try_from(self.urls.len()).ok()?;
        self.urls.push(url.to_owned());
        self.ids.insert(url.to_owned(), id);
        Some(id)
    }

    fn url(&self, id: u32) -> Option<&str> {
        self.urls.get(id as usize).map(String::as_str)
    }
}

/// The URLs one capability lets the copy load, numbered, and the rule that admits them.
pub(crate) struct ResourceTable {
    /// `/api/n/<node>/browser/{project}/dom/res/{capability}/`.
    prefix: String,
    entries: Mutex<Entries>,
}

impl ResourceTable {
    pub(crate) fn new(prefix: String) -> Self {
        Self {
            prefix,
            entries: Mutex::default(),
        }
    }

    /// What a URL in the copy becomes: a fragment of the copy's own document stays, an image or
    /// font `data:` URL stays, an `http`, `https` or `blob` URL becomes one of this table's, and
    /// anything else is refused.
    pub(crate) fn rewrite_url(
        &self,
        raw: &str,
        base: Option<&Url>,
        page: Option<&Url>,
    ) -> Option<String> {
        let raw = raw.trim();
        if raw.starts_with('#') {
            return Some(raw.to_owned());
        }
        let url = match base {
            Some(base) => base.join(raw),
            None => Url::parse(raw),
        }
        .ok()?;
        match url.scheme() {
            "data" => allowed_data(&url).then(|| url.into()),
            "http" | "https" | "blob" => same_document(&url, page).or_else(|| {
                let id = locked(&self.entries).id(url.as_str())?;
                Some(format!("{}{id}", self.prefix))
            }),
            _ => None,
        }
    }

    fn url(&self, id: u32) -> Option<String> {
        locked(&self.entries).url(id).map(str::to_owned)
    }
}

/// One DOM viewer's attachment to a tab: the 128-bit id in its resource URLs is the credential,
/// and it stops working once the viewer detaches.
pub struct Capability {
    id: String,
    browser: Arc<Browser>,
    tab: String,
    /// The viewer's own session, where the recorder's world lives.
    session: String,
    /// The recorder's world in the tab's main frame, while it runs.
    context: Mutex<Option<i64>>,
    table: Arc<ResourceTable>,
}

impl Capability {
    pub(crate) fn new(
        id: String,
        browser: Arc<Browser>,
        tab: String,
        session: String,
        resources: &str,
    ) -> Self {
        Self {
            table: Arc::new(ResourceTable::new(format!(
                "{}/{id}/",
                resources.trim_end_matches('/')
            ))),
            id,
            browser,
            tab,
            session,
            context: Mutex::default(),
        }
    }

    pub(crate) fn table(&self) -> Arc<ResourceTable> {
        Arc::clone(&self.table)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn set_context(&self, context: Option<i64>) {
        *locked(&self.context) = context;
    }

    /// Resource `id` as the tab loads it. A stylesheet comes back with its own URLs rewritten
    /// against its URL.
    pub async fn fetch(&self, id: u32) -> Result<Resource, ResourceError> {
        let url = self.table.url(id).ok_or(ResourceError::Unknown)?;
        let (body, declared) = match url.starts_with(BLOB_SCHEME) {
            true => self.read_blob(&url).await?,
            false => match self.cached(&url).await {
                Some(found) => found,
                None => self.load(&url).await?,
            },
        };
        if body.len() > MAX_RESOURCE_BYTES {
            return Err(ResourceError::TooLarge);
        }
        let content_type = content_type(&url, declared.as_deref());
        let body = match content_type == CSS_TYPE {
            true => self.stylesheet(&url, &body).into_bytes(),
            false => body,
        };
        Ok(Resource { body, content_type })
    }

    fn stylesheet(&self, url: &str, body: &[u8]) -> String {
        let base = Url::parse(url).ok();
        css::rewrite(&String::from_utf8_lossy(body), &mut |raw: &str| {
            self.table.rewrite_url(raw, base.as_ref(), None)
        })
    }

    fn tab_session(&self) -> Result<String, ResourceError> {
        self.browser
            .session_of(&self.tab)
            .map_err(|error| ResourceError::Failed(error.to_string()))
    }

    async fn call(
        &self,
        method: &str,
        params: Value,
        session: &str,
    ) -> Result<Value, ResourceError> {
        self.browser
            .cdp
            .call(method, params, Some(session))
            .await
            .map_err(|error| ResourceError::Failed(error.to_string()))
    }

    /// A response the tab already has, which keeps its cookies, `localhost` and auth for free.
    async fn cached(&self, url: &str) -> Option<(Vec<u8>, Option<String>)> {
        let loaded = self.browser.loaded(&self.tab, url)?;
        let session = self.tab_session().ok()?;
        let reply = self
            .call(
                "Network.getResponseBody",
                json!({ "requestId": loaded.request }),
                &session,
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

    async fn load(&self, url: &str) -> Result<(Vec<u8>, Option<String>), ResourceError> {
        let session = self.tab_session()?;
        let reply = self
            .call(
                "Network.loadNetworkResource",
                json!({ "frameId": self.tab, "url": url, "options": { "disableCache": false, "includeCredentials": true } }),
                &session,
            )
            .await?;
        let resource = &reply["resource"];
        let status = resource["httpStatusCode"].as_u64();
        if !resource["success"].as_bool().unwrap_or(false)
            || status.is_some_and(|status| !(200..300).contains(&status))
        {
            let why = resource["netErrorName"]
                .as_str()
                .map(str::to_owned)
                .or(status.map(|status| status.to_string()))
                .unwrap_or_default();
            return Err(ResourceError::Failed(why));
        }
        let declared = resource["headers"].as_object().and_then(|headers| {
            headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .and_then(|(_, value)| value.as_str())
                .map(str::to_owned)
        });
        let body = match resource["stream"].as_str() {
            Some(stream) => self.read(stream, &session).await?,
            None => Vec::new(),
        };
        Ok((body, declared))
    }

    async fn read(&self, stream: &str, session: &str) -> Result<Vec<u8>, ResourceError> {
        let mut body = Vec::new();
        let read = async {
            loop {
                let chunk = self
                    .call(
                        "IO.read",
                        json!({ "handle": stream, "size": READ_CHUNK }),
                        session,
                    )
                    .await?;
                let data = chunk["data"].as_str().unwrap_or_default();
                match chunk["base64Encoded"].as_bool().unwrap_or(false) {
                    true => body.extend(
                        STANDARD
                            .decode(data)
                            .map_err(|error| ResourceError::Failed(error.to_string()))?,
                    ),
                    false => body.extend_from_slice(data.as_bytes()),
                }
                if body.len() > MAX_RESOURCE_BYTES {
                    return Err(ResourceError::TooLarge);
                }
                if chunk["eof"].as_bool().unwrap_or(true) {
                    return Ok(());
                }
            }
        }
        .await;
        self.browser
            .cdp
            .notify("IO.close", json!({ "handle": stream }), Some(session));
        read.map(|()| body)
    }

    async fn read_blob(&self, url: &str) -> Result<(Vec<u8>, Option<String>), ResourceError> {
        let context = (*locked(&self.context))
            .ok_or_else(|| ResourceError::Failed(NO_RECORDER.to_owned()))?;
        let reply = self
            .call(
                CALL_FUNCTION_ON,
                json!({ "functionDeclaration": READ_BLOB, "executionContextId": context, "arguments": [{ "value": url }, { "value": MAX_RESOURCE_BYTES }], "awaitPromise": true, "returnByValue": true }),
                &self.session,
            )
            .await?;
        if let Some(details) = reply.get("exceptionDetails") {
            return Err(ResourceError::Failed(
                details["text"].as_str().unwrap_or_default().to_owned(),
            ));
        }
        let value = &reply["result"]["value"];
        if value["tooLarge"].as_bool() == Some(true) {
            return Err(ResourceError::TooLarge);
        }
        let body = STANDARD
            .decode(value["data"].as_str().unwrap_or_default())
            .map_err(|error| ResourceError::Failed(error.to_string()))?;
        Ok((body, value["type"].as_str().map(str::to_owned)))
    }
}

/// `#fragment` when `url` points into the copy's own document `page`.
pub(crate) fn same_document(url: &Url, page: Option<&Url>) -> Option<String> {
    let fragment = url.fragment()?;
    let mut bare = url.clone();
    bare.set_fragment(None);
    let mut page = page?.clone();
    page.set_fragment(None);
    (bare == page).then(|| format!("#{fragment}"))
}

fn media_type(url: &Url) -> String {
    url.path()
        .split([';', ','])
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn is_font(media: &str) -> bool {
    media.starts_with("font/") || FONT_TYPES.contains(&media)
}

fn allowed_data(url: &Url) -> bool {
    let media = media_type(url);
    DATA_IMAGES.contains(&media.as_str()) || is_font(&media)
}

/// The type the proxy serves `url` as: what the response declared, or what its extension says,
/// when it is an image, font, stylesheet, audio or video type, and [`OCTET_STREAM`] otherwise.
fn content_type(url: &str, declared: Option<&str>) -> String {
    let declared = declared
        .map(|declared| {
            declared
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|declared| {
            !declared.is_empty() && declared != OCTET_STREAM && declared != PLAIN_TEXT
        });
    let guessed = declared.or_else(|| {
        let path = Url::parse(url).ok()?.path().to_ascii_lowercase();
        let extension = path.rsplit_once('.')?.1.to_owned();
        EXTENSIONS
            .iter()
            .find(|(known, _)| *known == extension)
            .map(|(_, media)| (*media).to_owned())
    });
    match guessed {
        Some(media) if is_served(&media) => media,
        _ => OCTET_STREAM.to_owned(),
    }
}

fn is_served(media: &str) -> bool {
    let plain = media
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"/.+-".contains(&byte));
    plain
        && (media == CSS_TYPE
            || DATA_IMAGES.contains(&media)
            || is_font(media)
            || SERVED_PREFIXES
                .iter()
                .any(|prefix| media.starts_with(prefix)))
}

/// Every live capability of one project's browser, which the resource route looks up.
#[derive(Default)]
pub struct Capabilities(Mutex<HashMap<String, Arc<Capability>>>);

impl Capabilities {
    pub fn get(&self, id: &str) -> Option<Arc<Capability>> {
        locked(&self.0).get(id).cloned()
    }

    pub(crate) fn insert(&self, capability: Arc<Capability>) {
        locked(&self.0).insert(capability.id.clone(), capability);
    }

    pub(crate) fn remove(&self, id: &str) {
        locked(&self.0).remove(id);
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test]
    fn a_table_numbers_each_url_once() {
        let mut table = Entries::default();
        let first = table.id("http://a.test/x.png");
        let second = table.id("http://a.test/y.png");

        assert_eq!(
            (first, second, table.id("http://a.test/x.png")),
            (Some(0), Some(1), Some(0))
        );
        assert_eq!(table.url(1), Some("http://a.test/y.png"));
        assert_eq!(table.url(2), None);
    }

    #[test]
    fn a_full_table_refuses_new_urls() {
        let mut table = Entries::default();
        for index in 0..MAX_RESOURCES {
            table.id(&format!("http://a.test/{index}"));
        }
        assert_eq!(table.id("http://a.test/one-more"), None);
        assert_eq!(table.id("http://a.test/0"), Some(0));
    }

    #[test_case("http://a.test/x.png", Some("image/png"), "image/png" ; "declared_image")]
    #[test_case("http://a.test/x.css", Some("text/css; charset=utf-8"), "text/css" ; "declared_stylesheet")]
    #[test_case("http://a.test/f.woff2", Some("application/octet-stream"), "font/woff2" ; "font_guessed_from_its_extension")]
    #[test_case("http://a.test/page", Some("text/html"), OCTET_STREAM ; "html_refused")]
    #[test_case("http://a.test/app.js", Some("text/javascript"), OCTET_STREAM ; "script_refused")]
    #[test_case("http://a.test/x", Some("image/png\r\nx-evil: 1"), OCTET_STREAM ; "header_injection_refused")]
    #[test_case("http://a.test/x.svg", None, "image/svg+xml" ; "svg_by_extension")]
    fn the_proxy_serves_only_passive_types(url: &str, declared: Option<&str>, expected: &str) {
        assert_eq!(content_type(url, declared), expected);
    }

    #[test_case("data:image/png;base64,AAAA", true ; "png")]
    #[test_case("data:font/woff2;base64,AAAA", true ; "font")]
    #[test_case("data:text/html,<script>alert(1)</script>", false ; "html")]
    #[test_case("data:image/svg+xml,<svg/>", true ; "svg_image")]
    #[test_case("data:application/javascript,alert(1)", false ; "script")]
    fn data_urls_stay_only_for_images_and_fonts(url: &str, allowed: bool) {
        assert_eq!(allowed_data(&Url::parse(url).unwrap()), allowed);
    }

    #[test_case("http://a.test/page#top", Some("#top") ; "same_document")]
    #[test_case("http://a.test/other#top", None ; "other_document")]
    #[test_case("http://a.test/page", None ; "no_fragment")]
    fn a_fragment_of_the_page_stays_a_fragment(url: &str, expected: Option<&str>) {
        let page = Url::parse("http://a.test/page").unwrap();
        assert_eq!(
            same_document(&Url::parse(url).unwrap(), Some(&page)).as_deref(),
            expected
        );
    }
}
