//! `render.screenshot`: a page drawn in a throwaway tab of the project's browser, under the sandbox
//! and policy the web UI's frame serves HTML or SVG with. The tab lives in a browser
//! context of its own, which the tab list never shows, and goes when the capture is done.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time;

use crate::BrowserError;
use crate::cdp::{Cdp, CdpError, Event};
use crate::policy::{self, BLOCKED_BY_CLIENT, DOCUMENT, NO_SOCKETS, REQUEST_STAGE, RequestPolicy};
use crate::routes::CONTINUE_REQUEST;
use crate::tabs::Browser;

/// The policy a `render.html` page runs under, here and in the web UI's frame: scripts in an
/// opaque origin, HTTPS scripts, styles and images, and no fetch, WebSocket, form or frame.
pub const FRAME_CSP: &str = "sandbox allow-scripts; default-src 'none'; script-src https: 'unsafe-inline'; style-src https: 'unsafe-inline'; img-src https: data:; connect-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'";
/// Standalone SVG frames allow inline styling and embedded images and fonts, never scripts.
pub const SVG_FRAME_CSP: &str =
    "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:";
pub const MIN_SIDE: u32 = 100;
pub const MAX_SIDE: u32 = 2048;
pub const MAX_FULL_PAGE_HEIGHT: u32 = 4096;
pub const DEFAULT_WIDTH: u32 = 800;
pub const DEFAULT_HEIGHT: u32 = 600;
pub const SIZE_REFUSED: &str = "width and height must be whole pixels from 100 to 2048";
/// How long the page has to fire its load event before it is captured as far as it got.
const LOAD_DEADLINE: Duration = Duration::from_secs(10);
/// How long scripts that draw after the load event, or on the theme message, get before the
/// capture.
const SETTLE: Duration = Duration::from_millis(500);
const CALL_DEADLINE: Duration = Duration::from_secs(15);
/// Never resolved: the tab's Fetch handler answers it with the page before any lookup.
const PAGE_URL: &str = "https://render.caudra.invalid/";
const BLANK: &str = "about:blank";
const HTML_TYPE: &str = "text/html; charset=utf-8";
const SVG_TYPE: &str = "image/svg+xml";
const HTTP_OK: u16 = 200;
const THEME_MESSAGE: &str = "caudra:theme";
const SOCKS_SCHEME: &str = "socks5://";
/// Takes back the loopback bypass Chromium adds to every proxy.
const NO_IMPLICIT_BYPASS: &str = "<-loopback>";
const DENY: &str = "deny";
const CREATE_CONTEXT: &str = "Target.createBrowserContext";
const DISPOSE_CONTEXT: &str = "Target.disposeBrowserContext";
const THEME_VERSION: u32 = 1;
const THEME_COLORS: [&str; 9] = [
    "background",
    "foreground",
    "muted",
    "muted-foreground",
    "primary",
    "primary-foreground",
    "border",
    "accent",
    "accent-foreground",
];
/// The web UI's values for [`THEME_COLORS`] (`caudra-serve/web/src/index.css`).
const LIGHT_COLORS: [&str; 9] = [
    "oklch(1 0 0)",
    "oklch(0.145 0 0)",
    "oklch(0.97 0 0)",
    "oklch(0.52 0 0)",
    "oklch(0.205 0 0)",
    "oklch(0.985 0 0)",
    "oklch(0.922 0 0)",
    "oklch(0.97 0 0)",
    "oklch(0.205 0 0)",
];
const DARK_COLORS: [&str; 9] = [
    "oklch(0.145 0 0)",
    "oklch(0.985 0 0)",
    "oklch(0.269 0 0)",
    "oklch(0.708 0 0)",
    "oklch(0.922 0 0)",
    "oklch(0.205 0 0)",
    "oklch(1 0 0 / 10%)",
    "oklch(0.269 0 0)",
    "oklch(0.985 0 0)",
];
/// `background` of each theme in sRGB, behind a page that paints none.
const LIGHT_BACKGROUND: u8 = 255;
const DARK_BACKGROUND: u8 = 10;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

impl Theme {
    pub fn name(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// What the web UI posts a frame when it loads and when the theme changes.
    fn message(self) -> Value {
        let values = match self {
            Self::Light => LIGHT_COLORS,
            Self::Dark => DARK_COLORS,
        };
        let colors: Map<String, Value> = THEME_COLORS
            .iter()
            .zip(values)
            .map(|(name, value)| ((*name).to_owned(), json!(value)))
            .collect();
        json!({ "type": THEME_MESSAGE, "version": THEME_VERSION, "theme": self.name(), "colors": colors })
    }

    fn background(self) -> u8 {
        match self {
            Self::Light => LIGHT_BACKGROUND,
            Self::Dark => DARK_BACKGROUND,
        }
    }
}

/// The viewport a page is drawn in, and how much of it the capture takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// The whole page, up to [`MAX_FULL_PAGE_HEIGHT`], rather than the viewport.
    pub full_page: bool,
    pub theme: Theme,
}

impl Frame {
    pub fn new(
        width: Option<u32>,
        height: Option<u32>,
        full_page: bool,
        theme: Theme,
    ) -> Result<Self, String> {
        let frame = Self {
            width: width.unwrap_or(DEFAULT_WIDTH),
            height: height.unwrap_or(DEFAULT_HEIGHT),
            full_page,
            theme,
        };
        frame.checked()
    }

    fn checked(self) -> Result<Self, String> {
        let side = MIN_SIDE..=MAX_SIDE;
        match side.contains(&self.width) && side.contains(&self.height) {
            true => Ok(self),
            false => Err(SIZE_REFUSED.to_owned()),
        }
    }
}

/// A throwaway browser context the tab list never shows, which downloads nothing, and what listens
/// to its one page, gone however the work in it ends.
pub(crate) struct Throwaway<'a> {
    browser: &'a Browser,
    context: String,
    session: Option<String>,
}

impl<'a> Throwaway<'a> {
    /// A blank page in a new hidden context of `browser`, whose session's events go to `events`
    /// and whose every connection goes through the SOCKS5 proxy at `proxy`, loopback included.
    /// Answers with the page's target id.
    pub(crate) async fn open(
        browser: &'a Browser,
        events: mpsc::UnboundedSender<Event>,
        proxy: Option<SocketAddr>,
    ) -> Result<(Self, String), BrowserError> {
        let cdp = &browser.cdp;
        let options = match proxy {
            Some(proxy) => json!({
                "proxyServer": format!("{SOCKS_SCHEME}{proxy}"),
                "proxyBypassList": NO_IMPLICIT_BYPASS,
            }),
            None => json!({}),
        };
        let mut throwaway = Self {
            browser,
            context: created_context(cdp, options).await?,
            session: None,
        };
        browser.hide_context(&throwaway.context);
        cdp.call(
            "Browser.setDownloadBehavior",
            json!({ "behavior": DENY, "browserContextId": throwaway.context }),
            None,
        )
        .await?;
        let target = cdp
            .call(
                "Target.createTarget",
                json!({ "url": BLANK, "browserContextId": throwaway.context, "newWindow": true }),
                None,
            )
            .await?;
        let target = target["targetId"].as_str().unwrap_or_default().to_owned();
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
        cdp.subscribe_with(&session, events);
        throwaway.session = Some(session);
        browser.identify(throwaway.session()).await?;
        Ok((throwaway, target))
    }

    pub(crate) fn session(&self) -> &str {
        self.session.as_deref().unwrap_or_default()
    }
}

impl Drop for Throwaway<'_> {
    fn drop(&mut self) {
        let cdp = &self.browser.cdp;
        if let Some(session) = &self.session {
            cdp.unsubscribe(session);
        }
        dispose(cdp, &self.context);
        self.browser.retire_context(&self.context);
    }
}

/// A new browser context made with `options`, created by a task of its own, which disposes of the
/// context itself when the caller stopped waiting for it: a caller dropped while Chromium made the
/// context would leave it open.
async fn created_context(cdp: &Arc<Cdp>, options: Value) -> Result<String, BrowserError> {
    let (made, context) = oneshot::channel();
    let creating = Arc::clone(cdp);
    tokio::spawn(async move {
        let created = creating
            .call(CREATE_CONTEXT, options, None)
            .await
            .map(|created| {
                created["browserContextId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            });
        if let Err(Ok(context)) = made.send(created) {
            dispose(&creating, &context);
        }
    });
    context
        .await
        .map_err(|_| BrowserError::Cdp(CdpError::Closed))?
        .map_err(BrowserError::from)
}

fn dispose(cdp: &Cdp, context: &str) {
    cdp.notify(
        DISPOSE_CONTEXT,
        json!({ "browserContextId": context }),
        None,
    );
}

/// A PNG of `page` drawn in `frame`, as `{ png, width, height }` with the PNG in base64. It lacks
/// what `policy`, the one of the agent it is drawn for, blocks.
pub async fn screenshot(
    browser: &Browser,
    page: &str,
    frame: Frame,
    svg: bool,
    policy: Option<Arc<dyn RequestPolicy>>,
) -> Result<Value, BrowserError> {
    let frame = frame.checked().map_err(BrowserError::Refused)?;
    let cdp = &browser.cdp;
    let (sender, events) = mpsc::unbounded_channel();
    let (throwaway, _) = Throwaway::open(browser, sender, None).await?;
    let session = throwaway.session().to_owned();
    let (loaded, load) = oneshot::channel();
    let mut pattern = json!({ "urlPattern": "*", "requestStage": REQUEST_STAGE });
    let held = policy.is_some();
    if !held {
        pattern["resourceType"] = json!(DOCUMENT);
    }
    tokio::spawn(serve_page(
        Arc::clone(cdp),
        session.clone(),
        STANDARD.encode(page),
        svg,
        policy,
        events,
        loaded,
    ));
    let background = frame.theme.background();
    let session = Some(session.as_str());
    for (method, params) in [
        ("Page.enable", json!({})),
        ("Fetch.enable", json!({ "patterns": [pattern] })),
        (
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": frame.width, "height": frame.height, "deviceScaleFactor": 1, "mobile": false }),
        ),
        (
            "Emulation.setEmulatedMedia",
            json!({ "features": [{ "name": "prefers-color-scheme", "value": frame.theme.name() }] }),
        ),
        (
            "Emulation.setDefaultBackgroundColorOverride",
            json!({ "color": { "r": background, "g": background, "b": background, "a": 1 } }),
        ),
    ] {
        cdp.call(method, params, session).await?;
    }
    if held {
        cdp.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": NO_SOCKETS }),
            session,
        )
        .await?;
    }
    let navigated = cdp
        .call_within(
            "Page.navigate",
            json!({ "url": PAGE_URL }),
            session,
            CALL_DEADLINE,
        )
        .await?;
    if let Some(error) = navigated["errorText"]
        .as_str()
        .filter(|error| !error.is_empty())
    {
        return Err(BrowserError::Refused(format!(
            "the page did not load: {error}"
        )));
    }
    let _ = time::timeout(LOAD_DEADLINE, load).await;
    if !svg {
        let post_theme = format!("postMessage({}, '*')", frame.theme.message());
        cdp.call_within(
            "Runtime.evaluate",
            json!({ "expression": post_theme }),
            session,
            CALL_DEADLINE,
        )
        .await?;
    }
    time::sleep(SETTLE).await;
    let height = match frame.full_page {
        true => full_height(cdp, session).await?,
        false => frame.height,
    };
    let shot = cdp
        .call_within(
            "Page.captureScreenshot",
            json!({
                "format": "png",
                "clip": { "x": 0, "y": 0, "width": frame.width, "height": height, "scale": 1 },
                "captureBeyondViewport": frame.full_page,
            }),
            session,
            CALL_DEADLINE,
        )
        .await?;
    Ok(json!({ "png": shot["data"], "width": frame.width, "height": height }))
}

/// The page's own height, at least 1 and at most [`MAX_FULL_PAGE_HEIGHT`].
async fn full_height(cdp: &Cdp, session: Option<&str>) -> Result<u32, BrowserError> {
    let metrics = cdp
        .call_within("Page.getLayoutMetrics", json!({}), session, CALL_DEADLINE)
        .await?;
    let height = metrics["cssContentSize"]["height"]
        .as_f64()
        .unwrap_or_default()
        .ceil();
    Ok((height as u32).clamp(1, MAX_FULL_PAGE_HEIGHT))
}

/// Answers the tab's paused requests: [`PAGE_URL`] with `page` and the frame's policy, any other
/// navigation and what `policy` blocks with a refusal. Dismisses dialogs, which would hold the
/// capture, and says when the page loaded. Ends when the tab's events stop.
async fn serve_page(
    cdp: Arc<Cdp>,
    session: String,
    page: String,
    svg: bool,
    policy: Option<Arc<dyn RequestPolicy>>,
    mut events: mpsc::UnboundedReceiver<Event>,
    loaded: oneshot::Sender<()>,
) {
    let session = Some(session.as_str());
    let mut loaded = Some(loaded);
    let headers = if svg {
        json!([
            { "name": "Content-Type", "value": SVG_TYPE },
            { "name": "Content-Security-Policy", "value": SVG_FRAME_CSP },
            { "name": "X-Content-Type-Options", "value": "nosniff" },
            { "name": "Referrer-Policy", "value": "no-referrer" },
        ])
    } else {
        json!([
            { "name": "Content-Type", "value": HTML_TYPE },
            { "name": "Content-Security-Policy", "value": FRAME_CSP },
        ])
    };
    let allowed = |params: &Value| {
        let url = params["request"]["url"].as_str().unwrap_or_default();
        params["resourceType"] != DOCUMENT
            && policy
                .as_deref()
                .is_some_and(|policy| policy::refusal(policy, url).is_none())
    };
    while let Some(event) = events.recv().await {
        let params = &event["params"];
        match event["method"].as_str().unwrap_or_default() {
            "Fetch.requestPaused" if params["request"]["url"] == PAGE_URL => cdp.notify(
                "Fetch.fulfillRequest",
                json!({
                    "requestId": params["requestId"],
                    "responseCode": HTTP_OK,
                    "responseHeaders": headers,
                    "body": page,
                }),
                session,
            ),
            "Fetch.requestPaused" if allowed(params) => cdp.notify(
                CONTINUE_REQUEST,
                json!({ "requestId": params["requestId"] }),
                session,
            ),
            "Fetch.requestPaused" => cdp.notify(
                "Fetch.failRequest",
                json!({ "requestId": params["requestId"], "errorReason": BLOCKED_BY_CLIENT }),
                session,
            ),
            "Page.javascriptDialogOpening" => cdp.notify(
                "Page.handleJavaScriptDialog",
                json!({ "accept": false }),
                session,
            ),
            "Page.loadEventFired" => {
                if let Some(loaded) = loaded.take() {
                    let _ = loaded.send(());
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const CONTEXT: &str = "C1";

    #[test_case(None, None, Ok((DEFAULT_WIDTH, DEFAULT_HEIGHT)) ; "defaults")]
    #[test_case(Some(MIN_SIDE), Some(MAX_SIDE), Ok((MIN_SIDE, MAX_SIDE)) ; "at_the_bounds")]
    #[test_case(Some(MIN_SIDE - 1), None, Err(SIZE_REFUSED) ; "too_narrow")]
    #[test_case(None, Some(MAX_SIDE + 1), Err(SIZE_REFUSED) ; "too_tall")]
    fn a_frame_stays_in_bounds(
        width: Option<u32>,
        height: Option<u32>,
        expected: Result<(u32, u32), &str>,
    ) {
        let frame = Frame::new(width, height, false, Theme::Light);
        assert_eq!(
            frame.map(|frame| (frame.width, frame.height)),
            expected.map_err(str::to_owned)
        );
    }

    #[tokio::test]
    async fn a_context_made_for_a_caller_that_stopped_waiting_is_disposed() {
        let (cdp, mut sent) = Cdp::fake();
        let request = tokio::select! {
            _ = created_context(&cdp, json!({})) => panic!("Chromium answered no one"),
            request = sent.recv() => request.unwrap(),
        };
        let request: Value = serde_json::from_str(&request).unwrap();
        assert_eq!(request["method"], CREATE_CONTEXT);
        cdp.receive(&json!({ "id": request["id"], "result": { "browserContextId": CONTEXT } }));
        let disposed: Value = serde_json::from_str(&sent.recv().await.unwrap()).unwrap();
        assert_eq!(disposed["method"], DISPOSE_CONTEXT);
        assert_eq!(disposed["params"]["browserContextId"], CONTEXT);
    }

    #[test_case(Theme::Light, LIGHT_COLORS[0] ; "light")]
    #[test_case(Theme::Dark, DARK_COLORS[0] ; "dark")]
    fn the_theme_message_is_the_web_uis(theme: Theme, background: &str) {
        let message = theme.message();
        assert_eq!(message["type"], THEME_MESSAGE);
        assert_eq!(message["version"], THEME_VERSION);
        assert_eq!(message["theme"], theme.name());
        assert_eq!(message["colors"]["background"], background);
        assert_eq!(
            message["colors"].as_object().map(Map::len),
            Some(THEME_COLORS.len())
        );
    }
}
