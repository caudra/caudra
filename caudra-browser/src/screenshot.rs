//! A viewer's screenshot of the page it shows: the area the user chose, as an image, and the
//! elements in it as the page describes them.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio::time;

use crate::BrowserError;
use crate::origin;
use crate::render::MAX_FULL_PAGE_HEIGHT;
use crate::tabs::{Browser, ViewerSession};
use crate::viewer::GRAB_SCRIPT;
use crate::wire::{ServerMessage, Shot, ShotArea};

/// The smallest side of a region, in CSS pixels.
pub const MIN_SHOT_SIDE: f64 = 4.0;
/// The largest image the composer takes is 5 MiB, and the elements and other attachments share it.
pub const MAX_SHOT_BYTES: usize = 4 * 1024 * 1024;
/// The longest side of the image, in image pixels.
pub const MAX_SHOT_EDGE: f64 = 4096.0;
pub const AREA_TOO_SMALL: &str =
    "The area is too small to capture. Drag over a larger part of the page.";
pub const SHOT_TOO_LARGE: &str =
    "The screenshot is over 4 MiB even as a JPEG. Capture a smaller area.";
pub const SHOT_BUSY: &str = "A screenshot is already being taken.";
pub const NO_PAGE: &str = "No page is shown yet.";
pub const DIALOG_HOLDS: &str = "The page shows a dialog. Answer it, then take the screenshot.";
/// Image pixels per CSS pixel at most, however dense the viewer's screen.
const MAX_SHOT_DPR: f64 = 2.0;
const SHOT_JPEG_QUALITY: u8 = 80;
const PNG: &str = "image/png";
const JPEG: &str = "image/jpeg";
const METRICS_DEADLINE: Duration = Duration::from_secs(3);
/// How long each step of describing the page's elements may take before the shot goes without
/// them.
const ELEMENTS_DEADLINE: Duration = Duration::from_secs(5);
const SHOT_GROUP: &str = "caudra-shot";
const CALL_FUNCTION_ON: &str = "Runtime.callFunctionOn";
/// The grab script's description, without the elements it describes.
const WITHOUT_NODES: &str =
    "function() { const { nodes, ...described } = this; return described; }";
/// The element matching the area, or `null`, then each element listed.
const NODES: &str = "function() { return this.nodes; }";
/// A full page can take Chromium a while to draw.
const CAPTURE_DEADLINE: Duration = Duration::from_secs(15);
/// The most JSON the page's description of the elements may take.
const MAX_CONTEXT_BYTES: usize = 64 * 1024;

/// The page's scroll offset, viewport and content size, in CSS pixels, from
/// `Page.getLayoutMetrics`: what Chromium measured, not what the page says.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Metrics {
    scroll_x: f64,
    scroll_y: f64,
    width: f64,
    height: f64,
    content_width: f64,
    content_height: f64,
}

impl Metrics {
    fn of(reply: &Value) -> Self {
        let viewport = &reply["cssVisualViewport"];
        let content = &reply["cssContentSize"];
        let number = |value: &Value| value.as_f64().unwrap_or_default();
        Self {
            scroll_x: number(&viewport["pageX"]),
            scroll_y: number(&viewport["pageY"]),
            width: number(&viewport["clientWidth"]),
            height: number(&viewport["clientHeight"]),
            content_width: number(&content["width"]),
            content_height: number(&content["height"]),
        }
    }
}

/// The part of the page to capture, in document CSS pixels, and the image pixels per CSS pixel.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Clip {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    scale: f64,
}

impl Clip {
    fn image_size(&self) -> (u32, u32) {
        let side = |css: f64| (css * self.scale).round().max(1.0) as u32;
        (side(self.width), side(self.height))
    }

    /// `Page.captureScreenshot` parameters. Chromium multiplies `clip.scale` by the emulated
    /// device scale factor `dpr`.
    fn params(&self, area: &ShotArea, dpr: f64, mime: &str) -> Value {
        let clip = json!({ "x": self.x, "y": self.y, "width": self.width, "height": self.height, "scale": self.scale / dpr });
        let beyond = matches!(area, ShotArea::Full);
        match mime {
            JPEG => {
                json!({ "format": "jpeg", "quality": SHOT_JPEG_QUALITY, "clip": clip, "captureBeyondViewport": beyond })
            }
            _ => json!({ "format": "png", "clip": clip, "captureBeyondViewport": beyond }),
        }
    }
}

pub(crate) fn clip(area: &ShotArea, metrics: &Metrics, dpr: f64) -> Result<Clip, BrowserError> {
    let (x, y, width, height, scale) = match *area {
        ShotArea::Visible => (
            metrics.scroll_x,
            metrics.scroll_y,
            metrics.width,
            metrics.height,
            dpr.min(MAX_SHOT_DPR),
        ),
        ShotArea::Full => (
            0.0,
            0.0,
            metrics.content_width.max(1.0),
            metrics
                .content_height
                .clamp(1.0, f64::from(MAX_FULL_PAGE_HEIGHT)),
            1.0,
        ),
        ShotArea::Region {
            x,
            y,
            width,
            height,
        } => {
            let left = x.clamp(0.0, metrics.width);
            let top = y.clamp(0.0, metrics.height);
            let right = (x + width).clamp(0.0, metrics.width);
            let bottom = (y + height).clamp(0.0, metrics.height);
            if right - left < MIN_SHOT_SIDE || bottom - top < MIN_SHOT_SIDE {
                return Err(BrowserError::Refused(AREA_TOO_SMALL.to_owned()));
            }
            (
                metrics.scroll_x + left,
                metrics.scroll_y + top,
                right - left,
                bottom - top,
                dpr.min(MAX_SHOT_DPR),
            )
        }
    };
    if width < 1.0 || height < 1.0 {
        return Err(BrowserError::Refused(NO_PAGE.to_owned()));
    }
    Ok(Clip {
        x,
        y,
        width,
        height,
        scale: scale.min(MAX_SHOT_EDGE / width.max(height)),
    })
}

/// Starts the screenshot of `area` of `session`'s tab as `running`, unless one runs already.
pub(crate) fn start(
    running: &mut Option<JoinHandle<ServerMessage>>,
    session: Option<&ViewerSession>,
    area: ShotArea,
    dpr: f64,
) -> Result<(), BrowserError> {
    if running.is_some() {
        return Err(BrowserError::Refused(SHOT_BUSY.to_owned()));
    }
    let session = session.ok_or_else(|| BrowserError::Refused(NO_PAGE.to_owned()))?;
    let browser = Arc::clone(session.browser());
    let (tab, id) = (session.tab().to_owned(), session.id().to_owned());
    *running = Some(tokio::spawn(async move {
        let taken = browser
            .unless_dialog(&tab, take(&browser, &tab, &id, &area, dpr))
            .await
            .unwrap_or_else(|| Err(BrowserError::Refused(DIALOG_HOLDS.to_owned())));
        match taken {
            Ok((shot, context)) => ServerMessage::Screenshot {
                tab,
                area,
                shot: Some(shot),
                context,
                error: None,
            },
            Err(error) => ServerMessage::Screenshot {
                tab,
                area,
                shot: None,
                context: None,
                error: Some(error.to_string()),
            },
        }
    }));
    Ok(())
}

async fn take(
    browser: &Browser,
    tab: &str,
    session: &str,
    area: &ShotArea,
    dpr: f64,
) -> Result<(Shot, Option<Value>), BrowserError> {
    let metrics = browser
        .cdp
        .call_within(
            "Page.getLayoutMetrics",
            json!({}),
            Some(session),
            METRICS_DEADLINE,
        )
        .await?;
    let clip = clip(area, &Metrics::of(&metrics), dpr)?;
    let context = elements(
        browser,
        tab,
        session,
        &clip,
        matches!(area, ShotArea::Region { .. }),
    )
    .await;
    let mut mime = PNG;
    let mut data = capture(browser, tab, session, clip.params(area, dpr, mime)).await?;
    if decoded_len(&data) > MAX_SHOT_BYTES {
        mime = JPEG;
        data = capture(browser, tab, session, clip.params(area, dpr, mime)).await?;
        if decoded_len(&data) > MAX_SHOT_BYTES {
            return Err(BrowserError::Refused(SHOT_TOO_LARGE.to_owned()));
        }
    }
    let (width, height) = clip.image_size();
    let shot = Shot {
        mime: mime.to_owned(),
        data,
        width,
        height,
        scale: clip.scale,
        clip: [clip.x, clip.y, clip.width, clip.height],
    };
    Ok((shot, context))
}

async fn capture(
    browser: &Browser,
    tab: &str,
    session: &str,
    params: Value,
) -> Result<String, BrowserError> {
    let shot = browser
        .capture(tab, session, params, CAPTURE_DEADLINE)
        .await?;
    Ok(shot["data"].as_str().unwrap_or_default().to_owned())
}

/// The page's description of the elements in `clip`, from the grab script in its main world,
/// with where each comes from in the page's source. It is `None` when the page throws, takes
/// too long, or says too much.
async fn elements(
    browser: &Browser,
    tab: &str,
    session: &str,
    clip: &Clip,
    region: bool,
) -> Option<Value> {
    let area = json!({ "x": clip.x, "y": clip.y, "width": clip.width, "height": clip.height, "match": region });
    let expression = format!("({GRAB_SCRIPT}).call(null, {area})");
    let call =
        |method: &'static str, params: Value| browser.cdp.call(method, params, Some(session));
    let read = async {
        let reply = call(
            "Runtime.evaluate",
            json!({ "expression": expression, "awaitPromise": true, "objectGroup": SHOT_GROUP }),
        )
        .await
        .ok()?;
        if reply.get("exceptionDetails").is_some() {
            return None;
        }
        let object = reply["result"]["objectId"].as_str()?;
        let context = call(
            CALL_FUNCTION_ON,
            json!({ "objectId": object, "functionDeclaration": WITHOUT_NODES, "returnByValue": true }),
        )
        .await
        .ok()?["result"]["value"]
            .take();
        let nodes = call(
            CALL_FUNCTION_ON,
            json!({ "objectId": object, "functionDeclaration": NODES }),
        )
        .await
        .ok()?;
        let properties = call(
            "Runtime.getProperties",
            json!({ "objectId": nodes["result"]["objectId"], "ownProperties": true }),
        )
        .await
        .ok()?;
        let count = context["elements"].as_array().map_or(0, Vec::len) + 1;
        let mut backend = Vec::with_capacity(count);
        for index in 0..count {
            let name = index.to_string();
            let node = properties["result"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|property| property["name"] == name)
                .and_then(|property| property["value"]["objectId"].as_str());
            backend.push(match node {
                Some(node) => call("DOM.describeNode", json!({ "objectId": node }))
                    .await
                    .ok()
                    .and_then(|described| described["node"]["backendNodeId"].as_i64()),
                None => None,
            });
        }
        Some((context, backend))
    };
    let read = time::timeout(ELEMENTS_DEADLINE, read).await.ok().flatten();
    browser.cdp.notify(
        "Runtime.releaseObjectGroup",
        json!({ "objectGroup": SHOT_GROUP }),
        Some(session),
    );
    let (mut context, backend) = read.filter(|(context, _)| context.is_object())?;
    origin::describe_shot(browser, tab, &backend, &mut context).await;
    if !fits(&context) {
        origin::without_origins(&mut context);
    }
    Some(context).filter(fits)
}

fn fits(context: &Value) -> bool {
    context.to_string().len() <= MAX_CONTEXT_BYTES
}

fn decoded_len(base64: &str) -> usize {
    let padding = base64
        .bytes()
        .rev()
        .take_while(|byte| *byte == b'=')
        .count();
    (base64.len() / 4 * 3).saturating_sub(padding)
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use test_case::test_case;

    use super::*;

    const VIEWPORT_WIDTH: f64 = 1280.0;
    const VIEWPORT_HEIGHT: f64 = 800.0;
    const SCROLL_Y: f64 = 300.0;

    fn metrics(content_height: f64) -> Metrics {
        Metrics {
            scroll_x: 0.0,
            scroll_y: SCROLL_Y,
            width: VIEWPORT_WIDTH,
            height: VIEWPORT_HEIGHT,
            content_width: VIEWPORT_WIDTH,
            content_height,
        }
    }

    fn clip_of(x: f64, y: f64, width: f64, height: f64, scale: f64) -> Clip {
        Clip {
            x,
            y,
            width,
            height,
            scale,
        }
    }

    #[test_case(ShotArea::Visible, 1.0, clip_of(0.0, SCROLL_Y, VIEWPORT_WIDTH, VIEWPORT_HEIGHT, 1.0) ; "visible_scrolled")]
    #[test_case(ShotArea::Visible, 3.0, clip_of(0.0, SCROLL_Y, VIEWPORT_WIDTH, VIEWPORT_HEIGHT, MAX_SHOT_DPR) ; "visible_dense_screen_capped")]
    #[test_case(ShotArea::Region { x: 10.0, y: 20.0, width: 100.0, height: 50.0 }, 2.0, clip_of(10.0, SCROLL_Y + 20.0, 100.0, 50.0, 2.0) ; "region_offset_by_scroll")]
    #[test_case(ShotArea::Region { x: -20.0, y: 700.0, width: 100.0, height: 400.0 }, 1.0, clip_of(0.0, SCROLL_Y + 700.0, 80.0, 100.0, 1.0) ; "region_clamped_to_viewport")]
    #[test_case(ShotArea::Full, 2.0, clip_of(0.0, 0.0, VIEWPORT_WIDTH, 2000.0, 1.0) ; "full_page")]
    fn a_shot_clips_its_area(area: ShotArea, dpr: f64, expected: Clip) {
        assert_eq!(clip(&area, &metrics(2000.0), dpr), Ok(expected));
    }

    #[test]
    fn a_long_page_stops_at_the_full_page_height() {
        let clipped = clip(&ShotArea::Full, &metrics(50_000.0), 1.0).unwrap();
        assert_eq!(clipped.height, f64::from(MAX_FULL_PAGE_HEIGHT));
    }

    #[test]
    fn the_long_edge_stays_under_the_limit() {
        let wide = Metrics {
            content_width: 3000.0,
            ..metrics(MAX_SHOT_EDGE)
        };
        let clipped = clip(&ShotArea::Full, &wide, 1.0).unwrap();
        let (width, height) = clipped.image_size();
        assert_eq!(width.max(height), MAX_SHOT_EDGE as u32);
    }

    #[test_case(ShotArea::Region { x: 10.0, y: 10.0, width: 2.0, height: 100.0 } ; "too_narrow")]
    #[test_case(ShotArea::Region { x: 1300.0, y: 10.0, width: 100.0, height: 100.0 } ; "outside_the_viewport")]
    fn a_tiny_region_is_refused(area: ShotArea) {
        assert_eq!(
            clip(&area, &metrics(2000.0), 1.0),
            Err(BrowserError::Refused(AREA_TOO_SMALL.to_owned()))
        );
    }

    #[test]
    fn metrics_come_from_chromium_layout() {
        let reply = json!({
            "cssVisualViewport": { "pageX": 5.0, "pageY": SCROLL_Y, "clientWidth": VIEWPORT_WIDTH, "clientHeight": VIEWPORT_HEIGHT },
            "cssContentSize": { "x": 0.0, "y": 0.0, "width": VIEWPORT_WIDTH, "height": 2000.0 },
        });
        assert_eq!(
            Metrics::of(&reply),
            Metrics {
                scroll_x: 5.0,
                ..metrics(2000.0)
            }
        );
    }

    #[test_case(0 ; "empty")]
    #[test_case(1 ; "two_padding")]
    #[test_case(2 ; "one_padding")]
    #[test_case(3 ; "no_padding")]
    fn decoded_length_matches_base64(bytes: usize) {
        assert_eq!(decoded_len(&STANDARD.encode(vec![0; bytes])), bytes);
    }
}
