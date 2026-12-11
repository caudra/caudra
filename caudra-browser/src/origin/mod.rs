//! Where an element a user grabs comes from in the page's original source, on any page: where
//! script created it, its event listeners, the CSS rules that style it, its line in the HTML the
//! server sent, and what the page's framework says, each read through the page's source maps.
//! Everything here is best-effort: a part that fails or runs late is left out, never the grab.

mod html;
mod map;
mod path;
pub(crate) mod sources;

use std::collections::HashSet;
use std::iter;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::sync::{OnceCell, OwnedMutexGuard};
use tokio::task;
use tokio::time::{self, Instant};
use url::Url;

use self::html::Signature;
use self::map::{MAX_MAP_BYTES, data_url, mapping_url, snippet};
pub(crate) use self::map::{Mapping, SourceMap};
pub(crate) use self::path::is_library;
use self::path::{dev_host, display};
use self::sources::{MapRef, Sheet};
use crate::network::StackFrame;
use crate::tabs::Browser;

/// How long reading where one grab's elements come from may take.
pub(crate) const ORIGINS_DEADLINE: Duration = Duration::from_secs(3);
const FETCH_DEADLINE: Duration = Duration::from_millis(1500);
const MAX_CREATION_FRAMES: usize = 3;
/// Frames of a creation stack read before giving up on finding the app's own.
const MAX_FRAMES_READ: usize = 32;
const MAX_LISTENERS: usize = 5;
const MAX_RULES: usize = 5;
const MAX_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;
/// The most characters kept of a file name, function name or selector the page reports.
const MAX_NAME_CHARS: usize = 300;
const OBJECT_GROUP: &str = "caudra-origins";
/// What V8 names the top level of `eval`'d code, which says nothing of the app.
const EVAL_FRAME: &str = "eval";
const AUTHOR_ORIGIN: &str = "regular";
/// The attribute Vite's dev server puts on each `<style>` it injects, naming its source file.
const VITE_DEV_ID: &str = "data-vite-dev-id";
const SIGNATURE: &str = "signature";
const FRAMEWORK: &str = "framework";
/// What the grab script reports of a framework that the server resolves and drops.
const FRAMEWORK_HINTS: &[&str] = &["source", "frame"];
const ORIGINS: &str = "origins";
const PRIMARY: &str = "primary";
const SOURCE: &str = "source";
/// What a screenshot element keeps of its framework.
const ELEMENT_FRAMEWORK_KEYS: &[&str] = &["name", "component"];

/// A place in a file. Lines and columns count from 1.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Location {
    pub file: String,
    pub line: u32,
    pub column: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
}

impl Location {
    /// `file` as its author knows it, and the names the page reports clipped.
    pub(crate) fn new(file: &str, line: u32, column: u32, function: Option<&str>) -> Self {
        Self {
            file: clipped(display(file)),
            line,
            column,
            function: function.map(|name| clipped(name.to_owned())),
        }
    }
}

/// Where the text around a location can be read.
enum Text {
    Mapped {
        map: Arc<SourceMap>,
        line: u32,
        column: u32,
    },
    Script(String),
    Document,
    Unknown,
}

struct Located {
    at: Location,
    text: Text,
}

/// The script or stylesheet that names a map.
enum Owner<'a> {
    Script(&'a str),
    Sheet(&'a str),
}

/// Why a map was not read: one that is absent stays so for the page, one that ran late may not.
enum Unread {
    Absent,
    Late,
}

/// What to read of an element: everything, or only where it most likely comes from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Depth {
    Full,
    Primary,
}

/// Reads where elements of one tab come from, one grab at a time, until a deadline.
pub(crate) struct Origins<'a> {
    browser: &'a Browser,
    tab: &'a str,
    session: String,
    page: String,
    deadline: Instant,
    document: OnceCell<Option<String>>,
    _turn: OwnedMutexGuard<()>,
}

/// Adds where the element `backend` comes from to `payload`, the grab script's description of
/// it, and drops what the script reported only for the server.
pub(crate) async fn describe(browser: &Browser, tab: &str, backend: i64, payload: &mut Value) {
    let deadline = Instant::now() + ORIGINS_DEADLINE;
    let origins = match Origins::open(browser, tab, deadline).await {
        Some(origins) => Some(origins.of(backend, payload, Depth::Full).await),
        None => hinted(payload),
    };
    if let Some(origins) = origins {
        payload[ORIGINS] = origins;
    }
    strip_hints(payload);
}

/// Adds to each screenshot element its likely source, and to the element matching the area what
/// a grab of it says. `nodes` are the backend node ids of `context`'s match and elements, in
/// order.
pub(crate) async fn describe_shot(
    browser: &Browser,
    tab: &str,
    nodes: &[Option<i64>],
    context: &mut Value,
) {
    let deadline = Instant::now() + ORIGINS_DEADLINE;
    let origins = Origins::open(browser, tab, deadline).await;
    let mut found = Vec::with_capacity(nodes.len());
    for (index, node) in nodes.iter().enumerate() {
        let (depth, hints) = match index {
            0 => (Depth::Full, &context["match"]),
            _ => (Depth::Primary, &context["elements"][index - 1]),
        };
        found.push(match (&origins, node) {
            (Some(origins), Some(node)) if hints.is_object() => {
                Some(origins.of(*node, hints, depth).await)
            }
            _ => hinted(hints),
        });
    }
    drop(origins);
    let mut found = found.into_iter();
    if let Some(Some(origins)) = found.next()
        && context["match"].is_object()
    {
        context["match"][ORIGINS] = origins;
    }
    strip_hints(&mut context["match"]);
    for element in context["elements"].as_array_mut().into_iter().flatten() {
        if let Some(Some(origins)) = found.next() {
            element[SOURCE] = origins[PRIMARY].clone();
        }
        strip_hints(element);
        if let Some(framework) = element[FRAMEWORK].as_object_mut() {
            framework.retain(|key, _| ELEMENT_FRAMEWORK_KEYS.contains(&key.as_str()));
        }
    }
}

/// Where each of `frames`, the stack that started a request of tab `tab`, comes from through the
/// page's source maps: `None` for a frame no map covers.
pub(crate) async fn original_frames(
    browser: &Browser,
    tab: &str,
    frames: &[StackFrame],
) -> Vec<Option<Location>> {
    let deadline = Instant::now() + ORIGINS_DEADLINE;
    let Some(origins) = Origins::open(browser, tab, deadline).await else {
        return vec![None; frames.len()];
    };
    let mut found = Vec::with_capacity(frames.len());
    for frame in frames {
        let script = Some(frame.script.as_str()).filter(|script| !script.is_empty());
        let function = Some(frame.function.as_str()).filter(|name| !name.is_empty());
        let located = origins
            .locate(script, &frame.url, frame.line, frame.column, function)
            .await;
        found.push(
            located
                .filter(|located| matches!(located.text, Text::Mapped { .. }))
                .map(|located| located.at),
        );
    }
    found
}

/// Takes out what [`describe_shot`] added, for a context too large to send with it.
pub(crate) fn without_origins(context: &mut Value) {
    if let Some(matched) = context["match"].as_object_mut() {
        matched.remove(ORIGINS);
    }
    for element in context["elements"].as_array_mut().into_iter().flatten() {
        if let Some(element) = element.as_object_mut() {
            element.remove(SOURCE);
        }
    }
}

fn strip_hints(payload: &mut Value) {
    let Some(fields) = payload.as_object_mut() else {
        return;
    };
    fields.remove(SIGNATURE);
    if let Some(framework) = fields.get_mut(FRAMEWORK).and_then(Value::as_object_mut) {
        for hint in FRAMEWORK_HINTS {
            framework.remove(*hint);
        }
    }
}

/// What the page's framework names as an element's source, which is already original.
fn framework_source(framework: &Value) -> Option<Location> {
    let source = &framework["source"];
    let file = source["file"].as_str()?;
    let line = number(&source["line"]);
    (line > 0).then(|| Location::new(file, line, number(&source["column"]).max(1), None))
}

/// The origins of an element the tab could not be asked about: only its framework's word.
fn hinted(hints: &Value) -> Option<Value> {
    framework_source(&hints[FRAMEWORK]).map(|at| json!({ PRIMARY: at }))
}

impl<'a> Origins<'a> {
    pub(crate) async fn open(
        browser: &'a Browser,
        tab: &'a str,
        deadline: Instant,
    ) -> Option<Self> {
        let session = browser.session_of(tab).ok()?;
        let (turn, page) = browser.with_tab(tab, |entry| {
            (Arc::clone(&entry.sources.turn), entry.url.clone())
        })?;
        let turn = time::timeout_at(deadline, turn.lock_owned()).await.ok()?;
        match time::timeout_at(deadline, browser.capture_sources(tab)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::debug!(%error, tab, "could not track the tab's sources"),
            Err(_) => tracing::debug!(tab, "tracking the tab's sources ran out of time"),
        }
        Some(Self {
            browser,
            tab,
            session,
            page,
            deadline,
            document: OnceCell::new(),
            _turn: turn,
        })
    }

    /// `method`'s answer, or `None` when it fails or the deadline passes first.
    async fn call(&self, method: &str, params: Value) -> Option<Value> {
        let call = self.browser.cdp.call(method, params, Some(&self.session));
        time::timeout_at(self.deadline, call).await.ok()?.ok()
    }

    /// Why a call answered nothing: past the deadline, it may answer another time.
    fn unanswered(&self) -> Unread {
        match Instant::now() >= self.deadline {
            true => Unread::Late,
            false => Unread::Absent,
        }
    }

    /// Where element `backend` comes from, from the grab script's `hints` about it.
    async fn of(&self, backend: i64, hints: &Value, depth: Depth) -> Value {
        let framework = self.framework(&hints[FRAMEWORK]).await;
        let node = self.node_id(backend).await;
        let creation_limit = match depth {
            Depth::Full => MAX_CREATION_FRAMES,
            Depth::Primary => 1,
        };
        let created = match node {
            Some(node) => self.created(node, creation_limit).await,
            None => Vec::new(),
        };
        let document = match created.is_empty() {
            true => self.document_location(&hints[SIGNATURE]).await,
            false => None,
        };
        let (listeners, rules) = match (depth, node) {
            (Depth::Full, Some(node)) => (self.listeners(backend).await, self.rules(node).await),
            _ => (Vec::new(), Vec::new()),
        };
        let primary = framework
            .as_ref()
            .or(created.first())
            .or(document.as_ref())
            .or(listeners.first().map(|(_, located)| located));
        let mut origins = Map::new();
        if let Some(primary) = primary {
            origins.insert(PRIMARY.to_owned(), json!(primary.at));
            if depth == Depth::Full
                && let Some(snippet) = self.snippet(primary, &created).await
            {
                origins.insert("snippet".to_owned(), snippet);
            }
        }
        if depth == Depth::Full {
            let at = |located: &Located| json!(located.at);
            origins.insert("created".to_owned(), created.iter().map(at).collect());
            origins.insert(
                "listeners".to_owned(),
                listeners
                    .iter()
                    .map(|(event, located)| json!({ "event": event, "at": located.at }))
                    .collect(),
            );
            origins.insert("rules".to_owned(), rules.into_iter().collect());
            if let Some(document) = &document {
                origins.insert("document".to_owned(), json!(document.at));
            }
        }
        Value::Object(origins)
    }

    /// The session's id of node `backend`. Node ids need the document asked for first, and a
    /// navigation forgets it.
    async fn node_id(&self, backend: i64) -> Option<i64> {
        let push = || {
            self.call(
                "DOM.pushNodesByBackendIdsToFrontend",
                json!({ "backendNodeIds": [backend] }),
            )
        };
        let pushed = |reply: Option<Value>| reply?["nodeIds"][0].as_i64().filter(|id| *id > 0);
        if let Some(id) = pushed(push().await) {
            return Some(id);
        }
        self.call("DOM.getDocument", json!({ "depth": 0 })).await?;
        pushed(push().await)
    }

    async fn created(&self, node: i64, limit: usize) -> Vec<Located> {
        let Some(reply) = self
            .call("DOM.getNodeStackTraces", json!({ "nodeId": node }))
            .await
        else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for frame in reply["creation"]["callFrames"]
            .as_array()
            .into_iter()
            .flatten()
            .take(MAX_FRAMES_READ)
        {
            let url = frame["url"].as_str().unwrap_or_default();
            if !url.is_empty() && is_library(&display(url)) {
                continue;
            }
            let function = frame["functionName"]
                .as_str()
                .filter(|name| !name.is_empty() && *name != EVAL_FRAME);
            let located = self
                .locate(
                    frame["scriptId"].as_str(),
                    url,
                    number(&frame["lineNumber"]),
                    number(&frame["columnNumber"]),
                    function,
                )
                .await;
            if let Some(located) = located.filter(|located| !is_library(&located.at.file)) {
                found.push(located);
                if found.len() == limit {
                    break;
                }
            }
        }
        found
    }

    /// What the page's framework names as the element's source: already original, or a frame
    /// of the bundle to map.
    async fn framework(&self, framework: &Value) -> Option<Located> {
        if let Some(at) = framework_source(framework) {
            return Some(Located {
                at,
                text: Text::Unknown,
            });
        }
        let frame = &framework["frame"];
        let url = frame["url"].as_str()?;
        self.locate(
            None,
            url,
            number(&frame["line"]).saturating_sub(1),
            number(&frame["column"]).saturating_sub(1),
            None,
        )
        .await
        .filter(|located| !is_library(&located.at.file))
    }

    /// Where `line` and `column` of a script's resource, both from 0, come from. A script the tab
    /// no longer knows by its id, as after the page reloaded, is looked up by `url` instead.
    async fn locate(
        &self,
        script: Option<&str>,
        url: &str,
        line: u32,
        column: u32,
        function: Option<&str>,
    ) -> Option<Located> {
        let known = self
            .browser
            .with_tab(self.tab, |tab| {
                script
                    .and_then(|id| tab.sources.script(id).map(|script| (id.to_owned(), script)))
                    .or_else(|| {
                        Some(url)
                            .filter(|url| !url.is_empty())
                            .and_then(|url| tab.sources.script_at(url))
                    })
            })
            .flatten();
        let url = known
            .as_ref()
            .map_or(url, |(_, script)| script.url.as_str())
            .to_owned();
        if let Some((id, script)) = &known
            && let Some((own_line, own_column)) = script.own_position(line, column)
            && let Some(map) = self.map(Owner::Script(id), &script.url, &script.map).await
            && let Some(original) = map.lookup(own_line, own_column)
        {
            let at = Location::new(&original.source, original.line, original.column, function);
            return Some(Located {
                at,
                text: Text::Mapped {
                    map,
                    line: own_line,
                    column: own_column,
                },
            });
        }
        if url.is_empty() {
            return None;
        }
        let text = match known {
            _ if url == self.page => Text::Document,
            Some((id, _)) => Text::Script(id),
            None => Text::Unknown,
        };
        Some(Located {
            at: Location::new(&url, one_based(line), one_based(column), function),
            text,
        })
    }

    /// The map `reference` names for a script or stylesheet at `url`, read once per tab.
    async fn map(&self, owner: Owner<'_>, url: &str, reference: &MapRef) -> Option<Arc<SourceMap>> {
        let key = match (reference, &owner) {
            (MapRef::None, _) => return None,
            (MapRef::Url(reference), _) => join(url, reference)?.to_string(),
            (MapRef::Inline, Owner::Script(id)) => format!("script:{id}"),
            (MapRef::Inline, Owner::Sheet(id)) => format!("sheet:{id}"),
        };
        let cached = self
            .browser
            .with_tab(self.tab, |tab| tab.sources.cached_map(&key))
            .flatten();
        if let Some(cached) = cached {
            return cached;
        }
        let read = match reference {
            MapRef::Url(_) => self.fetch_map(&key, url).await,
            _ => self.inline_map(&owner, url).await,
        };
        let map = match read {
            Ok(map) => Some(Arc::new(map)),
            Err(Unread::Absent) => None,
            Err(Unread::Late) => return None,
        };
        self.browser.with_tab(self.tab, |tab| {
            tab.sources.cache_map(key, map.clone());
        });
        map
    }

    /// A map at `map_url`, which the script or stylesheet at `owner_url` names. The tab reads it
    /// only when it has the same scheme as its owner.
    async fn fetch_map(&self, map_url: &str, owner_url: &str) -> Result<SourceMap, Unread> {
        let url = Url::parse(map_url).map_err(|_| Unread::Absent)?;
        let same_scheme = Url::parse(owner_url).is_ok_and(|owner| owner.scheme() == url.scheme());
        if !same_scheme || !matches!(url.scheme(), "http" | "https" | "file") {
            return Err(Unread::Absent);
        }
        let bytes = self.fetch(map_url, MAX_MAP_BYTES).await?;
        self.parse(bytes, Some(url)).await
    }

    async fn inline_map(&self, owner: &Owner<'_>, url: &str) -> Result<SourceMap, Unread> {
        let text = match owner {
            Owner::Script(id) => self.script_source(id).await,
            Owner::Sheet(id) => self
                .call("CSS.getStyleSheetText", json!({ "styleSheetId": id }))
                .await
                .and_then(|reply| reply["text"].as_str().map(str::to_owned)),
        }
        .ok_or_else(|| self.unanswered())?;
        let bytes = mapping_url(&text)
            .and_then(data_url)
            .filter(|bytes| bytes.len() <= MAX_MAP_BYTES)
            .ok_or(Unread::Absent)?;
        self.parse(bytes, Url::parse(url).ok()).await
    }

    /// Parses a map off the async runtime, since a large one takes a while.
    async fn parse(&self, bytes: Vec<u8>, base: Option<Url>) -> Result<SourceMap, Unread> {
        let parsing = task::spawn_blocking(move || SourceMap::parse(&bytes, base.as_ref()));
        match time::timeout_at(self.deadline, parsing).await {
            Ok(Ok(Some(map))) => Ok(map),
            Ok(_) => Err(Unread::Absent),
            Err(_) => Err(Unread::Late),
        }
    }

    /// Where script `id`, loaded from `url`, starts in its document, from 0, when it is inline
    /// in one.
    pub(crate) fn inline_at(&self, id: &str, url: &str) -> Option<(u32, u32)> {
        let start = self
            .browser
            .with_tab(self.tab, |tab| tab.sources.script(id))
            .flatten()
            .map_or((0, 0), |script| (script.start_line, script.start_column));
        (start != (0, 0) || url == self.page).then_some(start)
    }

    /// The text of script `id`, loaded from `url`, and its map. The map of a script the tab no
    /// longer knows by its id is looked up by `url`.
    pub(crate) async fn script_text(
        &self,
        id: &str,
        url: &str,
    ) -> Option<(String, Option<Arc<SourceMap>>)> {
        let text = self.script_source(id).await?;
        let known = self
            .browser
            .with_tab(self.tab, |tab| {
                tab.sources
                    .script(id)
                    .map(|script| (id.to_owned(), script))
                    .or_else(|| tab.sources.script_at(url))
            })
            .flatten();
        let map = match known {
            Some((known_id, script)) => {
                self.map(Owner::Script(&known_id), &script.url, &script.map)
                    .await
            }
            None => None,
        };
        Some((text, map))
    }

    async fn script_source(&self, id: &str) -> Option<String> {
        let reply = self
            .call("Debugger.getScriptSource", json!({ "scriptId": id }))
            .await?;
        reply["scriptSource"].as_str().map(str::to_owned)
    }

    async fn fetch(&self, url: &str, max: usize) -> Result<Vec<u8>, Unread> {
        let deadline = self.deadline.min(Instant::now() + FETCH_DEADLINE);
        match time::timeout_at(deadline, self.browser.fetch_as_tab(self.tab, url, max)).await {
            Ok(Ok((body, _))) => Ok(body),
            Ok(Err(_)) => Err(Unread::Absent),
            Err(_) => Err(Unread::Late),
        }
    }

    /// The HTML the page came from. The tab asks the server for it again only on a development
    /// address, since elsewhere a second request may spend a one-time link.
    async fn document_text(&self) -> Option<&str> {
        self.document
            .get_or_init(|| async {
                let body = match Url::parse(&self.page).is_ok_and(|page| dev_host(&page)) {
                    true => self.fetch(&self.page, MAX_DOCUMENT_BYTES).await.ok()?,
                    false => {
                        let received =
                            self.browser
                                .received_by_tab(self.tab, &self.page, MAX_DOCUMENT_BYTES);
                        time::timeout_at(self.deadline, received).await.ok()??.0
                    }
                };
                Some(String::from_utf8_lossy(&body).into_owned())
            })
            .await
            .as_deref()
    }

    /// Where an element the HTML parser made starts in the document the server sent.
    async fn document_location(&self, signature: &Value) -> Option<Located> {
        let signature: Signature = serde_json::from_value(signature.clone()).ok()?;
        let (line, column) = html::locate(self.document_text().await?, &signature)?;
        Some(Located {
            at: Location::new(&self.page, line, column, None),
            text: Text::Document,
        })
    }

    async fn listeners(&self, backend: i64) -> Vec<(String, Located)> {
        let Some(object) = self
            .call(
                "DOM.resolveNode",
                json!({ "backendNodeId": backend, "objectGroup": OBJECT_GROUP }),
            )
            .await
        else {
            return Vec::new();
        };
        let Some(reply) = self
            .call(
                "DOMDebugger.getEventListeners",
                json!({ "objectId": object["object"]["objectId"], "depth": 0 }),
            )
            .await
        else {
            return Vec::new();
        };
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        for listener in reply["listeners"].as_array().into_iter().flatten() {
            let Some(located) = self
                .locate(
                    listener["scriptId"].as_str(),
                    "",
                    number(&listener["lineNumber"]),
                    number(&listener["columnNumber"]),
                    None,
                )
                .await
                .filter(|located| !is_library(&located.at.file))
            else {
                continue;
            };
            let event = clipped(listener["type"].as_str().unwrap_or_default().to_owned());
            if seen.insert((event.clone(), located.at.file.clone(), located.at.line)) {
                found.push((event, located));
                if found.len() == MAX_LISTENERS {
                    break;
                }
            }
        }
        found
    }

    /// The author rules that style node `node`, highest precedence first.
    async fn rules(&self, node: i64) -> Vec<Value> {
        let Some(reply) = self
            .call("CSS.getMatchedStylesForNode", json!({ "nodeId": node }))
            .await
        else {
            return Vec::new();
        };
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        for matched in reply["matchedCSSRules"]
            .as_array()
            .into_iter()
            .flatten()
            .rev()
        {
            let rule = &matched["rule"];
            if rule["origin"] != AUTHOR_ORIGIN {
                continue;
            }
            let Some(id) = rule["styleSheetId"].as_str() else {
                continue;
            };
            let Some(sheet) = self
                .browser
                .with_tab(self.tab, |tab| tab.sources.sheet(id))
                .flatten()
            else {
                continue;
            };
            let selectors = &rule["selectorList"]["selectors"];
            let selector = &selectors[number(&matched["matchingSelectors"][0]) as usize];
            let range = match selector["range"].is_object() {
                true => &selector["range"],
                false => &rule["style"]["range"],
            };
            let Some(at) = self
                .rule_location(
                    id,
                    &sheet,
                    number(&range["startLine"]),
                    number(&range["startColumn"]),
                )
                .await
                .filter(|at| !is_library(&at.file))
            else {
                continue;
            };
            if seen.insert((at.file.clone(), at.line, at.column)) {
                let text = selector["text"]
                    .as_str()
                    .or(rule["selectorList"]["text"].as_str())
                    .unwrap_or_default();
                found.push(json!({ "selector": clipped(text.to_owned()), "at": at }));
                if found.len() == MAX_RULES {
                    break;
                }
            }
        }
        found
    }

    /// Where a rule at `line` and `column` of stylesheet `id`, both from 0, comes from: through
    /// its map, else Vite's name for an injected `<style>`, else the stylesheet's own place.
    async fn rule_location(
        &self,
        id: &str,
        sheet: &Sheet,
        line: u32,
        column: u32,
    ) -> Option<Location> {
        if let Some(map) = self.map(Owner::Sheet(id), &sheet.url, &sheet.map).await
            && let Some(original) = map.lookup(line, column)
        {
            return Some(Location::new(
                &original.source,
                original.line,
                original.column,
                None,
            ));
        }
        if sheet.constructed {
            return None;
        }
        let local = |file: &str| Location::new(file, one_based(line), one_based(column), None);
        if !sheet.inline {
            return Some(local(&sheet.url));
        }
        if let Some(owner) = sheet.owner
            && let Some(file) = self.vite_dev_id(owner).await
        {
            return Some(local(&file));
        }
        // A `<style>` the parser read starts after its tag; one script added starts at 0:0 and
        // has no place in the document.
        if (sheet.start_line, sheet.start_column) == (0, 0) {
            return None;
        }
        let column = match line {
            0 => sheet.start_column.saturating_add(column),
            _ => column,
        };
        Some(Location::new(
            &sheet.url,
            one_based(sheet.start_line.saturating_add(line)),
            one_based(column),
            None,
        ))
    }

    async fn vite_dev_id(&self, owner: i64) -> Option<String> {
        let reply = self
            .call("DOM.describeNode", json!({ "backendNodeId": owner }))
            .await?;
        let attributes = reply["node"]["attributes"].as_array()?;
        attributes
            .chunks(2)
            .find(|pair| pair[0] == VITE_DEV_ID)
            .and_then(|pair| pair.get(1)?.as_str())
            .map(str::to_owned)
    }

    /// The lines around `primary`: from its own text, or from another location in the same file
    /// that has one.
    async fn snippet(&self, primary: &Located, created: &[Located]) -> Option<Value> {
        let same_file = created
            .iter()
            .filter(|other| other.at.file == primary.at.file);
        let mut text = None;
        for located in iter::once(primary).chain(same_file) {
            text = self.text(&located.text).await;
            if text.is_some() {
                break;
            }
        }
        let at = &primary.at;
        let lines = snippet(&text?, at.line, at.column)?;
        Some(
            json!({ "file": at.file, "start": lines.start, "focus": at.line, "lines": lines.lines }),
        )
    }

    async fn text(&self, text: &Text) -> Option<String> {
        match text {
            Text::Mapped { map, line, column } => {
                map.lookup(*line, *column)?.content.map(str::to_owned)
            }
            Text::Script(id) => self.script_source(id).await,
            Text::Document => self.document_text().await.map(str::to_owned),
            Text::Unknown => None,
        }
    }
}

impl Drop for Origins<'_> {
    fn drop(&mut self) {
        self.browser.cdp.notify(
            "Runtime.releaseObjectGroup",
            json!({ "objectGroup": OBJECT_GROUP }),
            Some(&self.session),
        );
    }
}

/// `reference` against the URL of the script or stylesheet that names it, or alone when it is
/// absolute or the owner has no URL.
fn join(base: &str, reference: &str) -> Option<Url> {
    Url::parse(base)
        .and_then(|base| base.join(reference))
        .or_else(|_| Url::parse(reference))
        .ok()
}

fn number(value: &Value) -> u32 {
    value
        .as_f64()
        .map_or(0, |number| number.clamp(0.0, f64::from(u32::MAX)) as u32)
}

/// A line or column counted from 0, counted from 1.
fn one_based(value: u32) -> u32 {
    value.saturating_add(1)
}

fn clipped(mut text: String) -> String {
    if let Some((end, _)) = text.char_indices().nth(MAX_NAME_CHARS) {
        text.truncate(end);
    }
    text
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("http://h/assets/app.js", "app.js.map", Some("http://h/assets/app.js.map") ; "relative")]
    #[test_case("http://h/assets/app.js", "/maps/app.js.map", Some("http://h/maps/app.js.map") ; "root_relative")]
    #[test_case("", "http://h/app.js.map", Some("http://h/app.js.map") ; "absolute_without_owner")]
    #[test_case("", "app.js.map", None ; "relative_without_owner")]
    fn a_map_url_resolves_against_its_owner(base: &str, reference: &str, expected: Option<&str>) {
        assert_eq!(join(base, reference).map(String::from).as_deref(), expected);
    }

    #[test]
    fn hints_for_the_server_leave_the_payload() {
        let mut payload = json!({
            "tag": "p",
            "signature": { "tag": "p", "index": 0, "count": 1 },
            "framework": { "name": "react", "component": "Card", "source": { "file": "a.tsx" }, "frame": { "url": "u" } },
        });
        strip_hints(&mut payload);
        assert_eq!(
            payload,
            json!({ "tag": "p", "framework": { "name": "react", "component": "Card" } })
        );
    }

    #[test]
    fn a_framework_source_stands_in_when_the_tab_cannot_be_asked() {
        let hints = json!({ "framework": { "source": { "file": "src/Card.tsx", "line": 4, "column": 2 } } });
        assert_eq!(
            hinted(&hints),
            Some(json!({ PRIMARY: { "file": "src/Card.tsx", "line": 4, "column": 2 } }))
        );
    }

    #[test]
    fn a_page_reported_name_is_clipped() {
        let long = "界".repeat(MAX_NAME_CHARS * 2);
        let at = Location::new("src/a.ts", 1, 1, Some(&long));
        assert_eq!(at.function.unwrap().chars().count(), MAX_NAME_CHARS);
    }

    #[test]
    fn origins_too_large_to_send_come_out() {
        let mut context = json!({
            "match": { "tag": "p", ORIGINS: { PRIMARY: { "file": "a.ts" } } },
            "elements": [{ "tag": "p", SOURCE: { "file": "a.ts" } }],
        });
        without_origins(&mut context);
        assert_eq!(
            context,
            json!({ "match": { "tag": "p" }, "elements": [{ "tag": "p" }] })
        );
    }
}
