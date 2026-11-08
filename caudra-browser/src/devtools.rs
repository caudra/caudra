//! Chrome's own DevTools frontend through the serve port. Its files come from the browser itself,
//! read through a hidden `devtools://` page, since a pipe-driven Chromium serves no HTTP. Its
//! socket gets a flattened session of its own on one tab, plus the child sessions the frontend
//! attaches to for that tab's frames and workers, and nothing else.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{self, Instant};

use crate::BrowserError;
use crate::tabs::Browser;

pub const FRONTEND_PAGE: &str = "devtools_app.html";
pub const NO_FRONTEND: &str = "DevTools needs Chrome or Chromium: the headless shell ships no DevTools frontend. Install the full Chrome for Testing from the Browser panel, or set `[browser] executable`.";
const BUNDLED: &str = "devtools://devtools/bundled/";
/// The page assets are read through. Its `ws` names no socket, so it never connects anywhere.
const READER_PAGE: &str = "devtools://devtools/bundled/devtools_app.html?ws=0.0.0.0:1/none";
const READER_READY: &str = "devtools:complete";
const READER_WAIT: Duration = Duration::from_secs(15);
const READER_POLL: Duration = Duration::from_millis(50);
const FALLBACK_TYPE: &str = "application/octet-stream";
const MAX_PATH_BYTES: usize = 512;
/// Runs before any DevTools module. A frame with an opaque origin throws on `localStorage`, where
/// DevTools keeps its settings, so it gets a store in memory instead.
const STORAGE_SHIM: &str = r#"<script>
(() => {
  try { window.localStorage.length; return; } catch {}
  const store = new Map([['screencastEnabled', 'false'], ['screencast-enabled', 'false']]);
  const storage = {
    get length() { return store.size; },
    key: index => [...store.keys()][index] ?? null,
    getItem: key => store.has(String(key)) ? store.get(String(key)) : null,
    setItem: (key, value) => { store.set(String(key), String(value)); },
    removeItem: key => { store.delete(String(key)); },
    clear: () => store.clear(),
  };
  Object.defineProperty(window, 'localStorage', { value: storage, configurable: true });
  Object.defineProperty(window, 'sessionStorage', { value: storage, configurable: true });
})();
</script>"#;
const READ_SCRIPT: &str = "(async (url) => { const response = await fetch(url); if (!response.ok) throw new Error('status ' + response.status); const bytes = new Uint8Array(await response.arrayBuffer()); let text = ''; for (let i = 0; i < bytes.length; i += 32768) text += String.fromCharCode.apply(null, bytes.subarray(i, i + 32768)); return [response.headers.get('content-type') || '', btoa(text)]; })";

#[derive(Debug)]
pub struct Asset {
    pub content_type: String,
    pub body: Vec<u8>,
}

/// The frontend's files, read once and kept: they are Chrome's own and carry no data.
#[derive(Default)]
pub struct Assets {
    cache: Mutex<HashMap<String, Arc<Asset>>>,
    reader: tokio::sync::Mutex<Option<(Weak<Browser>, String)>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether `path` names a file under the frontend's directory: no parent steps, no scheme, no
/// query.
pub fn is_asset_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH_BYTES
        && path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-./".contains(&byte))
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

impl Assets {
    pub async fn get(
        &self,
        browser: &Arc<Browser>,
        path: &str,
    ) -> Result<Arc<Asset>, BrowserError> {
        if !browser.devtools() {
            return Err(BrowserError::Refused(NO_FRONTEND.to_owned()));
        }
        if !is_asset_path(path) {
            return Err(BrowserError::Refused(format!("no DevTools file {path}")));
        }
        if let Some(hit) = locked(&self.cache).get(path) {
            return Ok(Arc::clone(hit));
        }
        let (content_type, body) = self.read(browser, path).await?;
        let body = match path.ends_with(".html") {
            true => with_shim(&String::from_utf8_lossy(&body)).into_bytes(),
            false => body,
        };
        let asset = Arc::new(Asset { content_type, body });
        locked(&self.cache).insert(path.to_owned(), Arc::clone(&asset));
        Ok(asset)
    }

    async fn read(
        &self,
        browser: &Arc<Browser>,
        path: &str,
    ) -> Result<(String, Vec<u8>), BrowserError> {
        let session = self.reader(browser).await?;
        let reply = browser
            .cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": format!("{READ_SCRIPT}({})", json!(format!("{BUNDLED}{path}"))), "awaitPromise": true, "returnByValue": true }),
                Some(&session),
            )
            .await?;
        if reply.get("exceptionDetails").is_some() {
            return Err(BrowserError::Refused(format!("no DevTools file {path}")));
        }
        let pair = &reply["result"]["value"];
        let content_type = match pair[0].as_str().unwrap_or_default() {
            "" => guess_type(path),
            named => named,
        };
        let body = STANDARD
            .decode(pair[1].as_str().unwrap_or_default())
            .map_err(|error| BrowserError::Refused(error.to_string()))?;
        Ok((content_type.to_owned(), body))
    }

    /// The hidden page on the `devtools://` origin that reads the bundled files, in a window of
    /// its own so it never pushes a tab of the user's into the background.
    async fn reader(&self, browser: &Arc<Browser>) -> Result<String, BrowserError> {
        let mut reader = self.reader.lock().await;
        if let Some((owner, session)) = reader.as_ref()
            && owner
                .upgrade()
                .is_some_and(|owner| Arc::ptr_eq(&owner, browser))
        {
            return Ok(session.clone());
        }
        let cdp = &browser.cdp;
        let created = cdp
            .call(
                "Target.createTarget",
                json!({ "url": READER_PAGE, "newWindow": true, "background": true }),
                None,
            )
            .await?;
        let target = created["targetId"].as_str().unwrap_or_default();
        browser.sync_window(target).await;
        let attached = cdp
            .call(
                "Target.attachToTarget",
                json!({ "targetId": target, "flatten": true }),
                None,
            )
            .await?;
        let session = attached["sessionId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let deadline = Instant::now() + READER_WAIT;
        let mut poll = time::interval(READER_POLL);
        loop {
            poll.tick().await;
            let state = cdp
                .call(
                    "Runtime.evaluate",
                    json!({ "expression": "location.protocol + document.readyState", "returnByValue": true }),
                    Some(&session),
                )
                .await
                .ok();
            if state.is_some_and(|state| state["result"]["value"] == READER_READY) {
                break;
            }
            if Instant::now() >= deadline {
                return Err(BrowserError::Refused(NO_FRONTEND.to_owned()));
            }
        }
        *reader = Some((Arc::downgrade(browser), session.clone()));
        Ok(session)
    }
}

/// Puts the shim right after the doctype, ahead of the frontend's CSP meta tag. A script ahead of
/// the doctype switches the frontend to quirks mode, where `height: 100%` resolves through
/// auto-height parents and the Console prompt grows to the viewport height, scrolling every
/// message out of view.
fn with_shim(html: &str) -> String {
    let at = html
        .to_ascii_lowercase()
        .find("<!doctype")
        .and_then(|start| html[start..].find('>').map(|end| start + end + 1))
        .unwrap_or(0);
    format!("{}{STORAGE_SHIM}{}", &html[..at], &html[at..])
}

fn guess_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("avif") => "image/avif",
        Some("woff2") => "font/woff2",
        Some("wasm") => "application/wasm",
        _ => FALLBACK_TYPE,
    }
}

/// Relays one DevTools frontend socket to tab `target` until `incoming` ends. The frontend talks
/// to its own session as if it were the browser's only one; messages naming any session besides
/// it and the children it attached are dropped.
pub async fn proxy(
    browser: Arc<Browser>,
    target: String,
    mut incoming: mpsc::Receiver<String>,
    outgoing: mpsc::UnboundedSender<String>,
) -> Result<(), BrowserError> {
    let cdp = Arc::clone(&browser.cdp);
    let attached = cdp
        .call(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            None,
        )
        .await?;
    let root = attached["sessionId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let (replies, mut events) = mpsc::unbounded_channel();
    cdp.subscribe_with(&root, replies.clone());
    let mut children: HashSet<String> = HashSet::new();
    loop {
        tokio::select! {
            message = incoming.recv() => {
                let Some(message) = message else { break };
                let Ok(mut message) = serde_json::from_str::<Value>(&message) else { continue };
                match message.get("sessionId").and_then(Value::as_str) {
                    None => message["sessionId"] = json!(root),
                    Some(session) if children.contains(session) => {}
                    Some(_) => continue,
                }
                cdp.forward(message, replies.clone());
            }
            event = events.recv() => {
                let Some(event) = event else { break };
                let mut event = (*event).clone();
                let from_root = event["sessionId"].as_str() == Some(root.as_str());
                if from_root && event.get("id").is_none() {
                    let child = event["params"]["sessionId"].as_str().map(str::to_owned);
                    match (event["method"].as_str(), child) {
                        (Some("Target.attachedToTarget"), Some(child)) => {
                            cdp.subscribe_with(&child, replies.clone());
                            children.insert(child);
                        }
                        (Some("Target.detachedFromTarget"), Some(child)) => {
                            cdp.unsubscribe(&child);
                            children.remove(&child);
                        }
                        _ => {}
                    }
                }
                if from_root && let Some(fields) = event.as_object_mut() {
                    fields.remove("sessionId");
                }
                if outgoing.send(event.to_string()).is_err() {
                    break;
                }
            }
        }
    }
    for child in &children {
        cdp.unsubscribe(child);
    }
    cdp.unsubscribe(&root);
    cdp.notify(
        "Target.detachFromTarget",
        json!({ "sessionId": root }),
        None,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const FRONTEND: &str = "<!-- Copyright -->\n<!DOCTYPE html>\n<meta http-equiv=\"Content-Security-Policy\" content=\"x\">";

    #[test]
    fn the_shim_follows_the_doctype() {
        let shimmed = with_shim(FRONTEND);
        let doctype = shimmed.find("<!DOCTYPE html>").unwrap();
        let shim = shimmed.find(STORAGE_SHIM).unwrap();
        let policy = shimmed.find("<meta").unwrap();
        assert!(doctype < shim && shim < policy, "{shimmed}");
    }

    #[test_case("devtools_app.html", true ; "page")]
    #[test_case("panels/elements/elements.js", true ; "nested")]
    #[test_case("../secret", false ; "parent")]
    #[test_case("a//b.js", false ; "empty_part")]
    #[test_case("/etc/passwd", false ; "absolute")]
    #[test_case("devtools_app.html?ws=evil", false ; "query")]
    #[test_case("", false ; "empty")]
    fn only_frontend_files_are_asset_paths(path: &str, allowed: bool) {
        assert_eq!(is_asset_path(path), allowed);
    }
}
