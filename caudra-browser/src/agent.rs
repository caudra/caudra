//! What the agent asks of the browser, as the `browser` module of `code` sends it, and what it
//! gets back. Anything the page wrote comes back marked `untrusted`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time;
use url::Url;

use crate::render::{self, Frame};
use crate::snapshot;
use crate::supervisor::Supervisor;
use crate::tabs::{Browser, CAPTURE_DEADLINE, Settled, normalize_url};
use crate::wire::{Dialog, Owner, ServerMessage};
use crate::{BrowserError, CdpError, Flavor};

pub const STALE_REF: &str = "not in this page's latest snapshot (the page navigated, or the ref never existed); take a new snapshot";
pub const REMOVED_REF: &str = "the element left the page; take a new snapshot";
pub const NO_BOX: &str = "the element has no box on the page (hidden or zero-sized)";
pub const DIALOG_OPEN: &str =
    "a JavaScript dialog is open and pauses the page; answer it with browser.dialog(accept)";
pub const SCHEME_REFUSED: &str = "the agent may open http, https, data: and about:blank URLs only";
pub const SCREENSHOT_FAILED: &str = "no screenshot: the page kept navigating or did not answer; wait for it with browser.wait_for() and try again";
/// What a terminal and the server it reaches over the control socket say to each other about the
/// agent's calls. Raise it when [`AgentCall`] or [`AgentReply`] changes shape or meaning.
pub const AGENT_PROTOCOL_VERSION: u32 = 3;
/// Where a terminal posts an [`AgentCall`], with the server's secret, below the prefix of the
/// server's own node.
pub const AGENT_PATH: &str = "/browser/agent";
const AGENT_SCHEMES: &[&str] = &["http", "https", "data"];
const BLANK: &str = "about:blank";
const DEFAULT_WAIT: Duration = Duration::from_secs(10);
const MAX_WAIT: Duration = Duration::from_secs(60);
const WAIT_POLL: Duration = Duration::from_millis(100);
/// Chromium can hold the capture after an overtaken one for about 10 s.
const RETRY_CAPTURE_DEADLINE: Duration = Duration::from_secs(15);
const LOADED: &str = "document.readyState === 'complete'";
const DEFAULT_KEY: &str = "Enter";
const CONNECTED: &str = "function() { return this.isConnected; }";
const CLEAR: &str = "function() { this.focus(); if ('value' in this) { this.value = ''; this.dispatchEvent(new Event('input', { bubbles: true })); } else if (this.isContentEditable) { this.textContent = ''; } }";
const SELECT: &str = "function(value) { const option = [...this.options].find(option => option.value === value || option.label === value); if (!option) throw new Error('no option ' + value); this.value = option.value; this.dispatchEvent(new Event('input', { bubbles: true })); this.dispatchEvent(new Event('change', { bubbles: true })); }";
/// Named keys `press` knows: `key`, `code`, and Windows virtual key code.
const NAMED_KEYS: &[(&str, &str, i64)] = &[
    ("Enter", "Enter", 13),
    ("Tab", "Tab", 9),
    ("Backspace", "Backspace", 8),
    ("Escape", "Escape", 27),
    ("Delete", "Delete", 46),
    ("ArrowLeft", "ArrowLeft", 37),
    ("ArrowUp", "ArrowUp", 38),
    ("ArrowRight", "ArrowRight", 39),
    ("ArrowDown", "ArrowDown", 40),
    ("Home", "Home", 36),
    ("End", "End", 35),
    ("PageUp", "PageUp", 33),
    ("PageDown", "PageDown", 34),
    (" ", "Space", 32),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActKind {
    Click,
    Hover,
    /// Replaces the field's value.
    Fill,
    /// Types after what the field holds.
    Type,
    Select,
    Press,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentRequest {
    Status,
    Open {
        url: String,
        /// A named profile, or the project's own, to open the tab in instead of the project's
        /// usual one. The server picks the browser by it.
        #[serde(default)]
        profile: Option<String>,
        /// Opens the tab in a throwaway context of its own, which shares no cookies or storage.
        #[serde(default)]
        incognito: bool,
    },
    Navigate {
        #[serde(default)]
        tab: Option<String>,
        url: String,
    },
    Snapshot {
        #[serde(default)]
        tab: Option<String>,
    },
    /// Answers with the PNG; the caller writes the file.
    Screenshot {
        #[serde(default)]
        tab: Option<String>,
    },
    Act {
        #[serde(default)]
        tab: Option<String>,
        #[serde(rename = "ref")]
        reference: String,
        kind: ActKind,
        #[serde(default)]
        value: Option<String>,
    },
    Evaluate {
        #[serde(default)]
        tab: Option<String>,
        expression: String,
    },
    Console {
        #[serde(default)]
        tab: Option<String>,
    },
    Network {
        #[serde(default)]
        tab: Option<String>,
    },
    WaitFor {
        #[serde(default)]
        tab: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        selector: Option<String>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    Dialog {
        #[serde(default)]
        tab: Option<String>,
        accept: bool,
        #[serde(default)]
        text: Option<String>,
    },
    /// Draws `page` in a throwaway tab, as the web UI frames a `render.html` page, and answers
    /// with the PNG; the caller writes the file.
    Render {
        page: String,
        frame: Frame,
    },
}

/// One agent call a terminal sends the running server: `request` on the browser of the project
/// `directory` belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentCall {
    pub version: u32,
    pub directory: PathBuf,
    pub request: AgentRequest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentReply {
    Ok(Value),
    Error(String),
}

impl From<Result<Value, String>> for AgentReply {
    fn from(answer: Result<Value, String>) -> Self {
        match answer {
            Ok(value) => Self::Ok(value),
            Err(message) => Self::Error(message),
        }
    }
}

impl From<AgentReply> for Result<Value, String> {
    fn from(reply: AgentReply) -> Self {
        match reply {
            AgentReply::Ok(value) => Ok(value),
            AgentReply::Error(message) => Err(message),
        }
    }
}

impl AgentRequest {
    /// Whether the call changes nothing the user sees: these also read tabs nobody controls.
    pub fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::Status
                | Self::Snapshot { .. }
                | Self::Screenshot { .. }
                | Self::Console { .. }
                | Self::Network { .. }
                | Self::WaitFor { .. }
                | Self::Render { .. }
        )
    }

    /// The tab the call names, when it names one.
    pub fn tab(&self) -> Option<&str> {
        match self {
            Self::Navigate { tab, .. }
            | Self::Snapshot { tab }
            | Self::Screenshot { tab }
            | Self::Act { tab, .. }
            | Self::Evaluate { tab, .. }
            | Self::Console { tab }
            | Self::Network { tab }
            | Self::WaitFor { tab, .. }
            | Self::Dialog { tab, .. } => tab.as_deref(),
            Self::Status | Self::Open { .. } | Self::Render { .. } => None,
        }
    }
}

/// Runs `request` on project `project`'s tabs of `supervisor`'s browser, starting it unless the
/// request only asks for status.
pub async fn run(
    supervisor: &Arc<Supervisor>,
    project: &str,
    request: AgentRequest,
) -> Result<Value, BrowserError> {
    if let AgentRequest::Status = request {
        return Ok(status(supervisor, project));
    }
    let browser = supervisor.browser().await?;
    match request {
        AgentRequest::Status => Ok(status(supervisor, project)),
        AgentRequest::Open { url, incognito, .. } => {
            let tab = browser
                .open(&reachable(&url)?, Owner::Agent, project, incognito)
                .await?;
            loaded(&browser, &tab).await
        }
        AgentRequest::Navigate { tab, url } => {
            let url = reachable(&url)?;
            let tab = agents(&browser, project, tab.as_deref())?;
            browser.navigate(&tab, &url).await?;
            loaded(&browser, &tab).await
        }
        AgentRequest::Snapshot { tab } => {
            snapshot(&browser, &readable(&browser, project, tab.as_deref())?).await
        }
        AgentRequest::Screenshot { tab } => {
            let tab = readable(&browser, project, tab.as_deref())?;
            let shot = screenshot(&browser, &tab).await?;
            Ok(json!({ "tab": tab, "png": shot["data"] }))
        }
        AgentRequest::Act {
            tab,
            reference,
            kind,
            value,
        } => {
            let tab = agents(&browser, project, tab.as_deref())?;
            act(&browser, &tab, &reference, kind, value.as_deref()).await
        }
        AgentRequest::Evaluate { tab, expression } => {
            let tab = agents(&browser, project, tab.as_deref())?;
            evaluate(&browser, &tab, &expression).await
        }
        AgentRequest::Console { tab } => {
            let tab = readable(&browser, project, tab.as_deref())?;
            let entries = browser.with_tab(&tab, |tab| json!(tab.console));
            Ok(json!({ "tab": tab, "entries": entries, "untrusted": true }))
        }
        AgentRequest::Network { tab } => {
            let tab = readable(&browser, project, tab.as_deref())?;
            let requests = browser.with_tab(&tab, |tab| {
                let current: Vec<_> = tab
                    .network
                    .iter()
                    .filter(|request| request.loader == tab.loader)
                    .map(|request| &request.entry)
                    .collect();
                json!(current)
            });
            Ok(json!({ "tab": tab, "requests": requests, "untrusted": true }))
        }
        AgentRequest::WaitFor {
            tab,
            text,
            selector,
            url,
            timeout_ms,
        } => {
            let tab = readable(&browser, project, tab.as_deref())?;
            let condition = match (text, selector, url) {
                (Some(text), _, _) => format!(
                    "!!document.body && document.body.innerText.includes({})",
                    json!(text)
                ),
                (_, Some(selector), _) => format!("!!document.querySelector({})", json!(selector)),
                (_, _, Some(url)) => format!("location.href.includes({})", json!(url)),
                _ => LOADED.to_owned(),
            };
            let within = timeout_ms
                .map_or(DEFAULT_WAIT, Duration::from_millis)
                .min(MAX_WAIT);
            let waited = wait_until(&browser, &tab, &condition, within).await?;
            Ok(json!({ "tab": tab, "waited_ms": waited.as_millis() as u64 }))
        }
        AgentRequest::Dialog { tab, accept, text } => {
            let tab = agents(&browser, project, tab.as_deref())?;
            browser
                .answer_dialog(&tab, accept, text.as_deref().unwrap_or_default())
                .await?;
            Ok(json!({ "tab": tab, "ok": true }))
        }
        AgentRequest::Render { page, frame } => render::screenshot(&browser, &page, frame).await,
    }
}

fn status(supervisor: &Supervisor, project: &str) -> Value {
    let browser = supervisor.current();
    json!({
        "running": browser.is_some(),
        "executable": supervisor.executable(),
        "devtools": supervisor.executable().flavor == Flavor::Full,
        "profile": supervisor.profile().name,
        "tabs": browser.as_ref().map(|browser| browser.summaries(project)).unwrap_or_default(),
        "active": browser.and_then(|browser| browser.active(project)),
        "untrusted": true,
    })
}

/// `url` as the agent may open it: a web page, a blank page or an inline document, never a local
/// file or one of the browser's own pages, which the agent's file permissions would not cover.
fn reachable(url: &str) -> Result<String, BrowserError> {
    let url = normalize_url(url);
    let allowed = url == BLANK
        || Url::parse(&url).is_ok_and(|parsed| AGENT_SCHEMES.contains(&parsed.scheme()));
    match allowed {
        true => Ok(url),
        false => Err(BrowserError::Refused(SCHEME_REFUSED.to_owned())),
    }
}

/// A tab of project `project` the agent may read: any but one the user controls.
fn readable(browser: &Browser, project: &str, tab: Option<&str>) -> Result<String, BrowserError> {
    let tab = browser.resolve(project, tab)?;
    match browser.owner(&tab) {
        Some(Owner::User) => Err(BrowserError::UserControls),
        _ => Ok(tab),
    }
}

/// A tab of project `project` the agent may change, which it controls from then on.
fn agents(browser: &Browser, project: &str, tab: Option<&str>) -> Result<String, BrowserError> {
    let tab = browser.resolve(project, tab)?;
    browser.claim_for_agent(&tab)?;
    Ok(tab)
}

/// A PNG of `tab`. A capture that a navigation overtook, or that Chromium left unanswered, is taken
/// once more after the page stopped loading.
async fn screenshot(browser: &Browser, tab: &str) -> Result<Value, BrowserError> {
    let session = browser.session_of(tab)?;
    let png = || json!({ "format": "png" });
    match browser
        .capture(tab, &session, png(), CAPTURE_DEADLINE)
        .await
    {
        Err(BrowserError::Navigated | BrowserError::Cdp(CdpError::Timeout(_))) => {
            let _ = time::timeout(DEFAULT_WAIT, browser.stopped_loading(tab)).await;
            browser
                .capture(tab, &session, png(), RETRY_CAPTURE_DEADLINE)
                .await
                .map_err(|error| BrowserError::Refused(format!("{SCREENSHOT_FAILED} ({error})")))
        }
        shot => shot,
    }
}

/// Where `tab` ended up once its page loaded, or as far as it got within [`DEFAULT_WAIT`].
async fn loaded(browser: &Browser, tab: &str) -> Result<Value, BrowserError> {
    let complete = wait_until(browser, tab, LOADED, DEFAULT_WAIT).await.is_ok();
    let info = browser
        .cdp
        .call("Target.getTargetInfo", json!({ "targetId": tab }), None)
        .await?;
    let info = &info["targetInfo"];
    Ok(
        json!({ "tab": tab, "url": info["url"], "title": info["title"], "loaded": complete, "untrusted": true }),
    )
}

async fn wait_until(
    browser: &Browser,
    tab: &str,
    condition: &str,
    within: Duration,
) -> Result<Duration, BrowserError> {
    let started = Instant::now();
    let session = browser.session_of(tab)?;
    let mut poll = time::interval(WAIT_POLL);
    loop {
        poll.tick().await;
        let reply = browser
            .cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": condition, "returnByValue": true }),
                Some(&session),
            )
            .await;
        if reply.is_ok_and(|reply| reply["result"]["value"] == json!(true)) {
            return Ok(started.elapsed());
        }
        if started.elapsed() >= within {
            return Err(BrowserError::Refused(format!(
                "timed out after {} ms waiting for {condition}",
                within.as_millis()
            )));
        }
    }
}

async fn snapshot(browser: &Browser, tab: &str) -> Result<Value, BrowserError> {
    if browser.with_tab(tab, |tab| tab.dialog.is_some()) == Some(true) {
        return Err(BrowserError::Refused(DIALOG_OPEN.to_owned()));
    }
    let session = browser.session_of(tab)?;
    browser
        .cdp
        .call("Accessibility.enable", json!({}), Some(&session))
        .await?;
    let tree = browser
        .cdp
        .call("Accessibility.getFullAXTree", json!({}), Some(&session))
        .await?;
    let nodes = tree["nodes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    browser
        .with_tab(tab, |state| {
            let text = snapshot::render(nodes, &mut state.refs);
            json!({ "tab": tab, "url": state.url, "title": state.title, "snapshot": text, "untrusted": true })
        })
        .ok_or_else(|| BrowserError::NoTab(tab.to_owned()))
}

struct Target {
    session: String,
    object: String,
    node: i64,
}

async fn resolve_ref(
    browser: &Browser,
    tab: &str,
    reference: &str,
) -> Result<Target, BrowserError> {
    let session = browser.session_of(tab)?;
    let stale = |why: &str| BrowserError::Refused(format!("stale ref {reference}: {why}"));
    let node = browser
        .with_tab(tab, |tab| tab.refs.node(reference))
        .flatten()
        .ok_or_else(|| stale(STALE_REF))?;
    let resolved = browser
        .cdp
        .call(
            "DOM.resolveNode",
            json!({ "backendNodeId": node }),
            Some(&session),
        )
        .await
        .map_err(|_| stale(REMOVED_REF))?;
    let object = resolved["object"]["objectId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let connected = browser
        .cdp
        .call(
            "Runtime.callFunctionOn",
            json!({ "objectId": object, "functionDeclaration": CONNECTED, "returnByValue": true }),
            Some(&session),
        )
        .await?;
    match connected["result"]["value"] == json!(true) {
        true => Ok(Target {
            session,
            object,
            node,
        }),
        false => Err(stale(REMOVED_REF)),
    }
}

async fn act(
    browser: &Browser,
    tab: &str,
    reference: &str,
    kind: ActKind,
    value: Option<&str>,
) -> Result<Value, BrowserError> {
    let target = resolve_ref(browser, tab, reference).await?;
    let session = Some(target.session.as_str());
    let cdp = &browser.cdp;
    let _ = cdp
        .call(
            "DOM.scrollIntoViewIfNeeded",
            json!({ "backendNodeId": target.node }),
            session,
        )
        .await;
    let (x, y) = center_of(browser, &target).await?;
    browser.publish(ServerMessage::AgentCursor {
        tab: tab.to_owned(),
        x,
        y,
        action: json!(kind).as_str().unwrap_or_default().to_owned(),
    });
    let mouse = |kind: &str, button: &str| json!({ "type": kind, "x": x, "y": y, "button": button, "clickCount": 1 });
    let mut steps: Vec<(&str, Value)> = Vec::new();
    match kind {
        ActKind::Hover => steps.push(("Input.dispatchMouseEvent", mouse("mouseMoved", "none"))),
        ActKind::Click => steps.extend([
            ("Input.dispatchMouseEvent", mouse("mouseMoved", "none")),
            ("Input.dispatchMouseEvent", mouse("mousePressed", "left")),
            ("Input.dispatchMouseEvent", mouse("mouseReleased", "left")),
        ]),
        ActKind::Fill | ActKind::Type => {
            let focus = match kind {
                ActKind::Fill => ("Runtime.callFunctionOn", json!({ "objectId": target.object, "functionDeclaration": CLEAR })),
                _ => ("DOM.focus", json!({ "backendNodeId": target.node })),
            };
            steps.extend([
                focus,
                ("Input.insertText", json!({ "text": value.unwrap_or_default() })),
            ]);
        }
        ActKind::Select => steps.push((
            "Runtime.callFunctionOn",
            json!({ "objectId": target.object, "functionDeclaration": SELECT, "arguments": [{ "value": value.unwrap_or_default() }] }),
        )),
        ActKind::Press => {
            steps.push(("DOM.focus", json!({ "backendNodeId": target.node })));
            steps.extend(key_events(value.unwrap_or(DEFAULT_KEY)));
        }
    }
    for (method, params) in steps {
        let step = browser
            .settle(tab, cdp.call(method, params, session))
            .await?;
        match step {
            Settled::Dialog(dialog) => return Ok(opened(tab, (x, y), dialog)),
            Settled::Done(reply) => page_exception(&reply)?,
        }
    }
    Ok(json!({ "tab": tab, "ok": true, "at": [x, y] }))
}

fn opened(tab: &str, (x, y): (f64, f64), dialog: Dialog) -> Value {
    json!({ "tab": tab, "ok": true, "at": [x, y], "dialog": dialog, "hint": DIALOG_OPEN, "untrusted": true })
}

async fn center_of(browser: &Browser, target: &Target) -> Result<(f64, f64), BrowserError> {
    let model = browser
        .cdp
        .call(
            "DOM.getContentQuads",
            json!({ "backendNodeId": target.node }),
            Some(&target.session),
        )
        .await
        .map_err(|_| BrowserError::Refused(NO_BOX.to_owned()))?;
    let quad: Vec<f64> = model["quads"][0]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_f64)
        .collect();
    let [x1, y1, x2, y2, x3, y3, x4, y4] = quad[..] else {
        return Err(BrowserError::Refused(NO_BOX.to_owned()));
    };
    Ok(((x1 + x2 + x3 + x4) / 4.0, (y1 + y2 + y3 + y4) / 4.0))
}

async fn evaluate(browser: &Browser, tab: &str, expression: &str) -> Result<Value, BrowserError> {
    let session = browser.session_of(tab)?;
    let call = browser.cdp.call(
        "Runtime.evaluate",
        json!({ "expression": expression, "awaitPromise": true, "returnByValue": true, "userGesture": true }),
        Some(&session),
    );
    match browser.settle(tab, call).await? {
        Settled::Dialog(dialog) => {
            Ok(json!({ "tab": tab, "dialog": dialog, "hint": DIALOG_OPEN, "untrusted": true }))
        }
        Settled::Done(reply) => {
            page_exception(&reply)?;
            Ok(json!({ "tab": tab, "value": reply["result"]["value"], "untrusted": true }))
        }
    }
}

fn page_exception(reply: &Value) -> Result<(), BrowserError> {
    match reply.get("exceptionDetails") {
        Some(details) => Err(BrowserError::Page(
            details["exception"]["description"]
                .as_str()
                .or(details["text"].as_str())
                .unwrap_or("exception")
                .to_owned(),
        )),
        None => Ok(()),
    }
}

/// The key down and up a press of `key` sends: a named key, or one character.
fn key_events(key: &str) -> [(&'static str, Value); 2] {
    let (code, virtual_key, text) = match NAMED_KEYS.iter().find(|(name, _, _)| *name == key) {
        Some((_, code, virtual_key)) => {
            let text = match key {
                "Enter" => "\r",
                " " => " ",
                _ => "",
            };
            ((*code).to_owned(), *virtual_key, text.to_owned())
        }
        None => {
            let character = key.chars().next().unwrap_or(' ');
            let code = match character {
                c if c.is_ascii_alphabetic() => format!("Key{}", c.to_ascii_uppercase()),
                c if c.is_ascii_digit() => format!("Digit{c}"),
                _ => String::new(),
            };
            (
                code,
                i64::from(u32::from(character.to_ascii_uppercase())),
                key.to_owned(),
            )
        }
    };
    let down = match text.is_empty() {
        true => "rawKeyDown",
        false => "keyDown",
    };
    [
        (
            "Input.dispatchKeyEvent",
            json!({ "type": down, "key": key, "code": code, "windowsVirtualKeyCode": virtual_key, "text": text }),
        ),
        (
            "Input.dispatchKeyEvent",
            json!({ "type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": virtual_key }),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(json!({"action": "status"}), AgentRequest::Status ; "status")]
    #[test_case(json!({"action": "act", "tab": "T", "ref": "@e2", "kind": "fill", "value": "hi"}), AgentRequest::Act { tab: Some("T".to_owned()), reference: "@e2".to_owned(), kind: ActKind::Fill, value: Some("hi".to_owned()) } ; "act")]
    #[test_case(json!({"action": "wait_for", "text": "Done"}), AgentRequest::WaitFor { tab: None, text: Some("Done".to_owned()), selector: None, url: None, timeout_ms: None } ; "wait_for")]
    #[test_case(json!({"action": "open", "url": "a"}), AgentRequest::Open { url: "a".to_owned(), profile: None, incognito: false } ; "open_in_the_projects_profile")]
    #[test_case(json!({"action": "open", "url": "a", "profile": "work", "incognito": true}), AgentRequest::Open { url: "a".to_owned(), profile: Some("work".to_owned()), incognito: true } ; "open_incognito_in_a_named_profile")]
    fn requests_parse_as_the_module_sends_them(value: Value, expected: AgentRequest) {
        assert_eq!(
            serde_json::from_value::<AgentRequest>(value).unwrap(),
            expected
        );
    }

    #[test_case("Enter", "keyDown", "Enter", 13 ; "enter_types_a_return")]
    #[test_case("Escape", "rawKeyDown", "Escape", 27 ; "escape_types_nothing")]
    #[test_case("a", "keyDown", "KeyA", 65 ; "letter")]
    fn a_press_sends_down_then_up(key: &str, down: &str, code: &str, virtual_key: i64) {
        let [(_, pressed), (_, released)] = key_events(key);
        assert_eq!(pressed["type"], down);
        assert_eq!(pressed["code"], code);
        assert_eq!(pressed["windowsVirtualKeyCode"], virtual_key);
        assert_eq!(released["type"], "keyUp");
    }

    #[test_case(AgentRequest::Status, true ; "status_reads")]
    #[test_case(AgentRequest::Evaluate { tab: None, expression: "1".to_owned() }, false ; "evaluate_changes")]
    #[test_case(AgentRequest::Open { url: "a".to_owned(), profile: None, incognito: true }, false ; "open_changes")]
    fn read_only_requests_are_the_reads(request: AgentRequest, read_only: bool) {
        assert_eq!(request.is_read_only(), read_only);
    }

    #[test_case("localhost:5173", Some("http://localhost:5173") ; "dev_server")]
    #[test_case("about:blank", Some("about:blank") ; "blank")]
    #[test_case("data:text/html,hi", Some("data:text/html,hi") ; "inline")]
    #[test_case("file:///etc/passwd", None ; "local_file")]
    #[test_case("chrome://settings", None ; "browser_page")]
    #[test_case("about:settings", None ; "about_alias")]
    #[test_case("javascript:alert(1)", None ; "script")]
    fn the_agent_opens_web_pages_only(url: &str, expected: Option<&str>) {
        let opened = reachable(url);
        match expected {
            Some(expected) => assert_eq!(opened, Ok(expected.to_owned())),
            None => assert_eq!(
                opened,
                Err(BrowserError::Refused(SCHEME_REFUSED.to_owned()))
            ),
        }
    }
}
