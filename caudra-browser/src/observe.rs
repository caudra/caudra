//! What the agent sees of a page: the elements it may act on, each with an id that names it for as
//! long as its document lives and a guard that tells whether it still is what the agent saw, the
//! text in view, and optionally the viewport with numbered boxes on those elements. One call into
//! the agent script, which runs in an isolated world the page cannot reach.

use std::hash::{DefaultHasher, Hash, Hasher};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task;

use crate::codrive::RunControl;
use crate::marks::{self, Image};
use crate::tabs::Browser;
use crate::wire::Dialog;
use crate::{BrowserError, agent};

pub const STALE_ELEMENT: &str =
    "the element changed or left the page since it was observed; observe again";
pub const NOT_OBSERVED: &str = "not an element of this observation";
pub const TOO_MANY_CROPS: &str = "too many crops for one observation";
/// Most crops one observation draws.
pub const MAX_CROPS: usize = 8;
const WORLD: &str = "caudra-agent";
/// Calls `method` of the agent script, which the world's first call sets up, so its ids last as
/// long as the world's document.
const CALL: &str = concat!(
    "function(method, args) { const agent = (globalThis.__caudraAgent ??= (",
    include_str!("../assets/agent.js"),
    ")()); return agent[method](...args); }"
);
const MAX_TEXT_CHARS: usize = 4000;
const MAX_NODES: usize = 30_000;
const MAX_ELEMENTS: usize = 200;
/// CSS pixels of the page around an element that its crop shows too.
const CROP_MARGIN: i64 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Click,
    /// Replaces what the field holds with `value`.
    Type,
    /// Chooses the option whose value or label is `value`.
    Select,
    /// Presses the key `value`, Enter by default, in the element or the page.
    Press,
    ScrollUp,
    ScrollDown,
    /// Waits up to `value` ms for the page to be still.
    Wait,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
    pub selected: bool,
}

/// One element the agent may act on or scroll.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Element {
    /// `e<N>`, the same for the same element in every observation of its document.
    pub id: String,
    /// What [`Op`]s on the element pass back, so one on an element that changed is refused.
    #[serde(default)]
    pub guard: String,
    pub role: String,
    pub label: String,
    /// `None` for a password or one-time code, whose value never leaves the page.
    pub value: Option<String>,
    pub sensitive: bool,
    /// Whether a sensitive field holds anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filled: Option<bool>,
    pub checked: Option<bool>,
    pub expanded: Option<bool>,
    pub selected: Option<bool>,
    pub disabled: bool,
    pub ops: Vec<Op>,
    /// `x`, `y`, width and height in CSS pixels of the top viewport.
    pub bbox: [i64; 4],
    pub in_viewport: bool,
    /// The text around the element, which tells apart elements with the same label.
    pub nearby: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<SelectOption>,
    /// How many options a `<select>` has, when more than `options` lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options_total: Option<usize>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewport {
    pub width: i64,
    pub height: i64,
    pub scroll_x: i64,
    pub scroll_y: i64,
    pub page_width: i64,
    pub page_height: i64,
}

/// What an observation left out to stay within its bounds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOut {
    pub elements: usize,
    pub text_chars: usize,
    /// Origins of frames from another site, whose content the observation cannot reach.
    pub frames: Vec<String>,
    /// Whether the scan stopped before the end of a very large page.
    pub scan_cut: bool,
    /// Whether a modal dialog is open, which leaves out the page behind it.
    pub behind_modal: bool,
}

/// A sign that the page wants a human: a verification interstitial, or a captcha on the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Challenge {
    Interstitial,
    Captcha,
}

/// An image of part of the page, with the element it shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Crop {
    pub element: String,
    #[serde(flatten)]
    pub image: Image,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub tab: String,
    pub url: String,
    pub title: String,
    /// Names this document at this URL: it changes when the page navigates, reloads or moves to
    /// another URL of its own.
    pub page_key: String,
    pub viewport: Viewport,
    pub elements: Vec<Element>,
    /// The text in view, in reading order and within a budget.
    pub text: String,
    pub left_out: LeftOut,
    pub challenge: Option<Challenge>,
    /// A JavaScript dialog that pauses the page: the observation then holds nothing else of it.
    pub dialog: Option<Dialog>,
    /// The viewport with a numbered box on each element in view, the number its id's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marks: Option<Image>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crops: Vec<Crop>,
    /// What the run that drives the tab reads before a step: `None` when no run drives it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunControl>,
    pub untrusted: bool,
}

/// What an observation keeps past its bound on elements, and what it tells of an earlier
/// observation of the same document.
#[derive(Default)]
pub(crate) struct Lens<'a> {
    /// Keeps every element whose label starts with this, ignoring case, so a match by label sees
    /// them all.
    pub label: Option<&'a str>,
    /// An earlier observation's [`Membership::scan`] and elements.
    pub since: Option<(u64, &'a [Element])>,
}

/// How an observation's elements stand against an earlier one's, which its bound on elements
/// alone does not tell.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct Membership {
    /// Numbers the observation among its document's.
    pub scan: u64,
    /// The earlier observation's elements still on the page that this one left out.
    pub unlisted: Vec<String>,
    /// This observation's elements the page already had at the earlier one.
    pub seen: Vec<String>,
}

/// What the agent script's `observe` answers.
#[derive(Deserialize)]
struct Scan {
    doc: String,
    url: String,
    title: String,
    viewport: Viewport,
    elements: Vec<Element>,
    text: String,
    left_out: LeftOut,
    challenge: Option<Challenge>,
    #[serde(flatten)]
    membership: Membership,
}

/// Calls `method` of the agent script in tab `tab`'s main frame with `args`, awaiting a promise.
/// The world, and with it every id, lasts until the document goes.
pub(crate) async fn call(
    browser: &Browser,
    tab: &str,
    method: &str,
    args: Value,
) -> Result<Value, BrowserError> {
    invoke(browser, tab, method, args, true)
        .await
        .map(|mut result| result["value"].take())
}

/// What `method` of the agent script answers as a remote object, such as the element it found.
pub(crate) async fn call_for_object(
    browser: &Browser,
    tab: &str,
    method: &str,
    args: Value,
) -> Result<Value, BrowserError> {
    invoke(browser, tab, method, args, false).await
}

async fn invoke(
    browser: &Browser,
    tab: &str,
    method: &str,
    args: Value,
    by_value: bool,
) -> Result<Value, BrowserError> {
    let session = browser.session_of(tab)?;
    let frame = browser.target_of(tab)?;
    let world = browser
        .cdp
        .call(
            "Page.createIsolatedWorld",
            json!({ "frameId": frame, "worldName": WORLD }),
            Some(&session),
        )
        .await?;
    let mut reply = browser
        .cdp
        .call(
            "Runtime.callFunctionOn",
            json!({
                "functionDeclaration": CALL,
                "executionContextId": world["executionContextId"],
                "arguments": [{ "value": method }, { "value": args }],
                "returnByValue": by_value,
                "awaitPromise": true,
            }),
            Some(&session),
        )
        .await?;
    agent::page_exception(&reply)?;
    Ok(reply["result"].take())
}

/// The guard of `element` in document `doc` at `url`: it changes with the element's role,
/// label, value or surrounding text, and when the page moves to another URL or document, where
/// element ids start again.
pub(crate) fn guard(doc: &str, url: &str, element: &Element) -> String {
    let mut hasher = DefaultHasher::new();
    (
        doc,
        url,
        &element.id,
        &element.role,
        &element.label,
        &element.value,
        element.filled,
        &element.nearby,
    )
        .hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn page_key(doc: &str, url: &str) -> String {
    let mut hasher = DefaultHasher::new();
    (doc, url).hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Observes tab `tab`, with the marked viewport when `marks` and a crop of each element `crops`
/// names.
pub(crate) async fn observe(
    browser: &Browser,
    tab: &str,
    marks: bool,
    crops: &[String],
) -> Result<Observation, BrowserError> {
    observing(browser, tab, marks, crops, &Lens::default())
        .await
        .map(|(observation, _)| observation)
}

/// Observes tab `tab` through `lens`.
pub(crate) async fn observe_through(
    browser: &Browser,
    tab: &str,
    lens: &Lens<'_>,
) -> Result<(Observation, Membership), BrowserError> {
    observing(browser, tab, false, &[], lens).await
}

async fn observing(
    browser: &Browser,
    tab: &str,
    marks: bool,
    crops: &[String],
    lens: &Lens<'_>,
) -> Result<(Observation, Membership), BrowserError> {
    if crops.len() > MAX_CROPS {
        return Err(BrowserError::Refused(format!(
            "{TOO_MANY_CROPS}: at most {MAX_CROPS}"
        )));
    }
    let (since, known) = lens.since.map_or((None, Vec::new()), |(scan, elements)| {
        (
            Some(scan),
            elements.iter().map(|element| &element.id).collect(),
        )
    });
    let config = json!({
        "maxText": MAX_TEXT_CHARS,
        "maxNodes": MAX_NODES,
        "maxElements": MAX_ELEMENTS,
        "label": lens.label,
        "since": since,
        "known": known,
    });
    let scan = match browser
        .unless_dialog(tab, call(browser, tab, "observe", json!([config])))
        .await
    {
        Some(scan) => scan?,
        None => return Ok((paused(browser, tab)?, Membership::default())),
    };
    let Scan {
        doc,
        url,
        title,
        viewport,
        mut elements,
        text,
        left_out,
        challenge,
        membership,
    } = serde_json::from_value(scan).map_err(|error| BrowserError::Page(error.to_string()))?;
    for element in &mut elements {
        element.guard = guard(&doc, &url, element);
    }
    let mut observation = Observation {
        tab: tab.to_owned(),
        page_key: page_key(&doc, &url),
        url,
        title,
        viewport,
        elements,
        text,
        left_out,
        challenge,
        dialog: None,
        marks: None,
        crops: Vec::new(),
        run: None,
        untrusted: true,
    };
    if marks {
        let shot = capture(browser, tab, json!({ "format": "png" })).await?;
        let boxes: Vec<_> = observation
            .elements
            .iter()
            .filter(|element| element.in_viewport)
            .map(|element| (element.id.clone(), element.bbox))
            .collect();
        let width = viewport.width;
        observation.marks = Some(
            task::spawn_blocking(move || marks::draw(&shot, width, &boxes))
                .await
                .map_err(|error| BrowserError::Refused(error.to_string()))??,
        );
    }
    for id in crops {
        let element = observation
            .elements
            .iter()
            .find(|element| element.id == *id)
            .ok_or_else(|| BrowserError::Refused(format!("{id}: {NOT_OBSERVED}")))?;
        let [x, y, width, height] = element.bbox;
        let (left, top) = ((x - CROP_MARGIN).max(0), (y - CROP_MARGIN).max(0));
        let clip = json!({
            "x": left + viewport.scroll_x,
            "y": top + viewport.scroll_y,
            "width": x + width + CROP_MARGIN - left,
            "height": y + height + CROP_MARGIN - top,
            "scale": 1,
        });
        let shot = capture(browser, tab, json!({ "format": "png", "clip": clip })).await?;
        let image = task::spawn_blocking(move || marks::fit(&shot))
            .await
            .map_err(|error| BrowserError::Refused(error.to_string()))??;
        observation.crops.push(Crop {
            element: id.clone(),
            image,
        });
    }
    if (observation.marks.is_some() || !observation.crops.is_empty())
        && !same_page(browser, tab, &observation.page_key).await
    {
        observation.marks = None;
        observation.crops.clear();
    }
    Ok((observation, membership))
}

/// Whether tab `tab` still shows the page `key` names, so the captures before show that page.
async fn same_page(browser: &Browser, tab: &str, key: &str) -> bool {
    let Ok(page) = call(browser, tab, "page", json!([])).await else {
        return false;
    };
    let field = |name: &str| page[name].as_str().unwrap_or_default().to_owned();
    page_key(&field("doc"), &field("url")) == key
}

/// The observation of a tab a JavaScript dialog pauses: the dialog, and what the tab last showed.
fn paused(browser: &Browser, tab: &str) -> Result<Observation, BrowserError> {
    browser
        .with_tab(tab, |state| Observation {
            tab: tab.to_owned(),
            url: state.url.clone(),
            title: state.title.clone(),
            page_key: String::new(),
            viewport: Viewport::default(),
            elements: Vec::new(),
            text: String::new(),
            left_out: LeftOut::default(),
            challenge: None,
            dialog: state.dialog.clone(),
            marks: None,
            crops: Vec::new(),
            run: None,
            untrusted: true,
        })
        .ok_or_else(|| BrowserError::NoTab(tab.to_owned()))
}

async fn capture(browser: &Browser, tab: &str, params: Value) -> Result<Vec<u8>, BrowserError> {
    let shot = agent::screenshot(browser, tab, params).await?;
    STANDARD
        .decode(shot["data"].as_str().unwrap_or_default())
        .map_err(|error| BrowserError::Refused(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://shop.test/cart";
    const DOC: &str = "0011223344556677";
    const RELOADED_DOC: &str = "8899aabbccddeeff";

    fn element() -> Element {
        Element {
            id: "e3".to_owned(),
            guard: String::new(),
            role: "button".to_owned(),
            label: "Remove".to_owned(),
            value: None,
            sensitive: false,
            filled: None,
            checked: None,
            expanded: None,
            selected: None,
            disabled: false,
            ops: vec![Op::Click],
            bbox: [10, 20, 80, 24],
            in_viewport: true,
            nearby: "Blue mug Remove".to_owned(),
            options: Vec::new(),
            options_total: None,
        }
    }

    #[test]
    fn the_guard_holds_while_the_element_stays_what_it_was() {
        let mut moved = element();
        moved.bbox = [10, 400, 80, 24];
        moved.in_viewport = false;

        assert_eq!(guard(DOC, URL, &element()), guard(DOC, URL, &moved));
    }

    #[test]
    fn the_guard_breaks_when_the_element_now_stands_for_something_else() {
        let original = guard(DOC, URL, &element());
        let relabelled = Element {
            nearby: "Red mug Remove".to_owned(),
            ..element()
        };
        let retyped = Element {
            value: Some("2".to_owned()),
            ..element()
        };

        assert_ne!(guard(DOC, URL, &relabelled), original);
        assert_ne!(guard(DOC, URL, &retyped), original);
        assert_ne!(
            guard(DOC, "https://shop.test/checkout", &element()),
            original
        );
        assert_ne!(guard(RELOADED_DOC, URL, &element()), original);
    }
}
