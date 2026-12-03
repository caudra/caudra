//! What a tab's debugger and CSS agents tell of its scripts and stylesheets, the maps read for
//! them, and whether the tab records where script creates each node.

use std::collections::HashMap;
use std::mem;
use std::num::NonZeroUsize;
use std::sync::Arc;

use lru::LruCache;
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use url::Url;

use super::map::SourceMap;
use super::number;
use super::path::dev_host;
use crate::BrowserError;
use crate::tabs::Browser;

/// Scripts and stylesheets a tab keeps track of. A page past these, such as a webpack app built
/// with `eval` for each module, goes without the rest.
const MAX_SCRIPTS: usize = 20_000;
const MAX_SHEETS: usize = 5_000;
const MAX_CACHED_MAPS: NonZeroUsize = NonZeroUsize::new(8).unwrap();
/// Bytes of maps a tab keeps past the one read last.
const MAX_CACHED_MAP_BYTES: usize = 64 * 1024 * 1024;
/// Bytes of scripts the page no longer uses that V8 keeps for the debugger.
const MAX_SCRIPTS_CACHE: usize = 16 * 1024 * 1024;
const DATA_SCHEME: &str = "data:";
const DOCUMENT_TYPE: &str = "Document";
pub(crate) const RECORD_STACKS: &str = "DOM.setNodeStackTracesEnabled";

/// Where a script or stylesheet says its map is.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MapRef {
    None,
    Url(String),
    /// A `data:` URL, read again from the script or stylesheet's own text when needed, so a large
    /// map is never kept twice.
    Inline,
}

impl MapRef {
    fn of(url: &str) -> Self {
        match url {
            "" => Self::None,
            url if url.starts_with(DATA_SCHEME) => Self::Inline,
            url => Self::Url(url.to_owned()),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Script {
    pub url: String,
    pub map: MapRef,
    /// Where the script starts in its resource, from 0: an inline `<script>`'s place in the
    /// document. Positions in the script count from the resource's start, its map's from its own.
    pub start_line: u32,
    pub start_column: u32,
}

impl Script {
    /// Where `line` and `column` of the script's resource, both from 0, fall in the script.
    pub(crate) fn own_position(&self, line: u32, column: u32) -> Option<(u32, u32)> {
        let own_line = line.checked_sub(self.start_line)?;
        let own_column = match own_line {
            0 => column.checked_sub(self.start_column)?,
            _ => column,
        };
        Some((own_line, own_column))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Sheet {
    pub url: String,
    pub map: MapRef,
    /// Where the stylesheet starts in its resource, from 0: a `<style>` element's place in the
    /// document.
    pub start_line: u32,
    pub start_column: u32,
    pub inline: bool,
    pub constructed: bool,
    pub owner: Option<i64>,
}

pub(crate) struct Sources {
    /// Whether the tab's own session runs the debugger and CSS agents.
    pub capturing: bool,
    /// Whether the tab records node creation stacks.
    pub stacks: bool,
    scripts: HashMap<String, Script>,
    sheets: HashMap<String, Sheet>,
    maps: LruCache<String, Option<Arc<SourceMap>>>,
    cached_bytes: usize,
    /// Held while one grab reads the tab: node ids from `DOM.getDocument` are the session's, and
    /// another grab asking again renumbers them.
    pub turn: Arc<AsyncMutex<()>>,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            capturing: false,
            stacks: false,
            scripts: HashMap::new(),
            sheets: HashMap::new(),
            maps: LruCache::new(MAX_CACHED_MAPS),
            cached_bytes: 0,
            turn: Arc::default(),
        }
    }
}

impl Sources {
    pub(crate) fn on_event(&mut self, method: &str, params: &Value) {
        match method {
            "Debugger.scriptParsed" => {
                let id = text(&params["scriptId"]);
                if self.scripts.len() < MAX_SCRIPTS || self.scripts.contains_key(&id) {
                    self.scripts.insert(
                        id,
                        Script {
                            url: text(&params["url"]),
                            map: MapRef::of(params["sourceMapURL"].as_str().unwrap_or_default()),
                            start_line: number(&params["startLine"]),
                            start_column: number(&params["startColumn"]),
                        },
                    );
                }
            }
            "CSS.styleSheetAdded" => {
                let header = &params["header"];
                let id = text(&header["styleSheetId"]);
                if self.sheets.len() < MAX_SHEETS || self.sheets.contains_key(&id) {
                    self.sheets.insert(
                        id,
                        Sheet {
                            url: text(&header["sourceURL"]),
                            map: MapRef::of(header["sourceMapURL"].as_str().unwrap_or_default()),
                            start_line: number(&header["startLine"]),
                            start_column: number(&header["startColumn"]),
                            inline: header["isInline"].as_bool().unwrap_or(false),
                            constructed: header["isConstructed"].as_bool().unwrap_or(false),
                            owner: header["ownerNode"].as_i64(),
                        },
                    );
                }
            }
            "CSS.styleSheetRemoved" => {
                self.sheets
                    .remove(params["styleSheetId"].as_str().unwrap_or_default());
            }
            "Runtime.executionContextsCleared" => {
                self.scripts.clear();
                self.maps.clear();
                self.cached_bytes = 0;
            }
            "DOM.documentUpdated" => self.sheets.clear(),
            _ => {}
        }
    }

    pub(crate) fn script(&self, id: &str) -> Option<Script> {
        self.scripts.get(id).cloned()
    }

    /// A script loaded from `url`, with its id.
    pub(crate) fn script_at(&self, url: &str) -> Option<(String, Script)> {
        self.scripts
            .iter()
            .find(|(_, script)| script.url == url)
            .map(|(id, script)| (id.clone(), script.clone()))
    }

    pub(crate) fn sheet(&self, id: &str) -> Option<Sheet> {
        self.sheets.get(id).cloned()
    }

    /// The map read before under `key`, or `None` when none was: `Some(None)` is a script or
    /// stylesheet known to have no readable map.
    pub(crate) fn cached_map(&mut self, key: &str) -> Option<Option<Arc<SourceMap>>> {
        self.maps.get(key).cloned()
    }

    pub(crate) fn cache_map(&mut self, key: String, map: Option<Arc<SourceMap>>) {
        self.cached_bytes += cost(&map);
        if let Some((_, replaced)) = self.maps.push(key, map) {
            self.cached_bytes -= cost(&replaced);
        }
        while self.cached_bytes > MAX_CACHED_MAP_BYTES && self.maps.len() > 1 {
            let Some((_, evicted)) = self.maps.pop_lru() else {
                break;
            };
            self.cached_bytes -= cost(&evicted);
        }
    }

    /// Whether the tab's node creation stacks change for a main-frame document request, and to
    /// what. It records them for apps under development only, since every node script creates
    /// costs a stack trace.
    pub(crate) fn stacks_for(&mut self, request: &Value, tab: &str) -> Option<bool> {
        if request["type"] != DOCUMENT_TYPE || request["frameId"].as_str() != Some(tab) {
            return None;
        }
        self.stacks_at(request["request"]["url"].as_str().unwrap_or_default())
    }

    /// Whether the tab's node creation stacks change for a document at `url`, and to what.
    pub(crate) fn stacks_at(&mut self, url: &str) -> Option<bool> {
        let wanted = Url::parse(url).is_ok_and(|url| dev_host(&url));
        (wanted != self.stacks).then(|| {
            self.stacks = wanted;
            wanted
        })
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn cost(map: &Option<Arc<SourceMap>>) -> usize {
    map.as_deref().map_or(0, SourceMap::cost)
}

/// Lets tab `id` capture its sources again when the capture under way stopped short, failed or
/// dropped, such as for a dialog the page opened.
struct Unmark<'a> {
    browser: &'a Browser,
    id: &'a str,
}

impl Drop for Unmark<'_> {
    fn drop(&mut self) {
        self.browser
            .with_tab(self.id, |tab| tab.sources.capturing = false);
    }
}

impl Browser {
    /// Records, or stops recording, where script creates each node of tab `id`, and starts
    /// tracking its scripts and stylesheets when it records.
    pub(crate) async fn record_stacks(&self, id: &str, on: bool) {
        let Ok(session) = self.session_of(id) else {
            return;
        };
        if let Err(error) = self
            .cdp
            .call(RECORD_STACKS, json!({ "enable": on }), Some(&session))
            .await
        {
            tracing::debug!(%error, tab = id, "could not set node creation stacks");
        }
        if on && let Err(error) = self.capture_sources(id).await {
            tracing::debug!(%error, tab = id, "could not track the tab's sources");
        }
    }

    /// Turns on the debugger and CSS agents in tab `id`'s own session, once, and takes in the
    /// scripts and stylesheets they report on the way. Chromium sends those before it answers
    /// the enable call, so they are all here when the first call returns. A call while another
    /// runs returns at once.
    pub(crate) async fn capture_sources(&self, id: &str) -> Result<(), BrowserError> {
        let session = self.session_of(id)?;
        let claimed = self
            .with_tab(id, |tab| !mem::replace(&mut tab.sources.capturing, true))
            .unwrap_or(false);
        if !claimed {
            return Ok(());
        }
        let unmark = Unmark { browser: self, id };
        let started = self.start_capture(id, session).await;
        if started.is_ok() {
            mem::forget(unmark);
        }
        started
    }

    async fn start_capture(&self, id: &str, session: String) -> Result<(), BrowserError> {
        let (sender, mut reported) = mpsc::unbounded_channel();
        self.cdp.subscribe_with(&session, sender);
        let session = Some(session.as_str());
        self.cdp
            .call(
                "Debugger.enable",
                json!({ "maxScriptsCacheSize": MAX_SCRIPTS_CACHE }),
                session,
            )
            .await?;
        self.cdp
            .call(
                "Debugger.setSkipAllPauses",
                json!({ "skip": true }),
                session,
            )
            .await?;
        // A `debugger` statement may have paused the page between the two calls.
        let _ = self.cdp.call("Debugger.resume", json!({}), session).await;
        self.cdp.call("CSS.enable", json!({}), session).await?;
        self.with_tab(id, |tab| {
            while let Ok(event) = reported.try_recv() {
                tab.sources.on_event(
                    event["method"].as_str().unwrap_or_default(),
                    &event["params"],
                );
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("", MapRef::None ; "none")]
    #[test_case("data:application/json;base64,e30=", MapRef::Inline ; "inline")]
    #[test_case("app.js.map", MapRef::Url("app.js.map".to_owned()) ; "url")]
    fn a_map_reference_keeps_no_data_url(url: &str, expected: MapRef) {
        assert_eq!(MapRef::of(url), expected);
    }

    #[test]
    fn a_navigation_forgets_scripts_and_maps() {
        let mut sources = Sources::default();
        sources.on_event(
            "Debugger.scriptParsed",
            &json!({ "scriptId": "7", "url": "http://h/app.js", "sourceMapURL": "app.js.map" }),
        );
        sources.cache_map("http://h/app.js.map".to_owned(), None);
        assert_eq!(
            sources.script("7").unwrap().map,
            MapRef::Url("app.js.map".to_owned())
        );

        sources.on_event("Runtime.executionContextsCleared", &json!({}));

        assert!(sources.script("7").is_none());
        assert!(sources.cached_map("http://h/app.js.map").is_none());
    }

    #[test_case(10, 30, Some((0, 10)) ; "first_line")]
    #[test_case(14, 3, Some((4, 3)) ; "later_line")]
    #[test_case(9, 0, None ; "before_the_script")]
    #[test_case(10, 5, None ; "before_its_first_column")]
    fn an_inline_script_counts_from_its_own_start(
        line: u32,
        column: u32,
        expected: Option<(u32, u32)>,
    ) {
        let mut sources = Sources::default();
        sources.on_event(
            "Debugger.scriptParsed",
            &json!({ "scriptId": "1", "url": "http://h/", "startLine": 10, "startColumn": 20 }),
        );
        let script = sources.script("1").unwrap();
        assert_eq!(script.own_position(line, column), expected);
    }

    #[test_case("Document", "T", "http://localhost:5173/", Some(true) ; "dev_document")]
    #[test_case("Document", "T", "https://example.com/", None ; "public_document_unchanged")]
    #[test_case("Document", "child", "http://localhost/", None ; "subframe")]
    #[test_case("Script", "T", "http://localhost/app.js", None ; "not_a_document")]
    fn creation_stacks_follow_the_main_document(
        kind: &str,
        frame: &str,
        url: &str,
        expected: Option<bool>,
    ) {
        let request = json!({ "type": kind, "frameId": frame, "request": { "url": url } });
        assert_eq!(Sources::default().stacks_for(&request, "T"), expected);
    }

    #[test]
    fn leaving_a_dev_host_stops_creation_stacks() {
        let mut sources = Sources::default();
        assert_eq!(sources.stacks_at("http://127.0.0.1:3000/"), Some(true));
        assert_eq!(sources.stacks_at("http://127.0.0.1:3000/next"), None);
        assert_eq!(sources.stacks_at("https://example.com/"), Some(false));
    }
}
