//! What the agent sees of a page: the elements it may act on, each with an id that names it for as
//! long as its document lives and a guard that tells whether it still is what the agent saw, the
//! text in view, and optionally the viewport with numbered boxes on those elements. One call into
//! the agent script, which runs in an isolated world the page cannot reach, and one into each frame
//! of another origin.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::future;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task;
use tokio::time::{self, Instant};
use url::Url;

use crate::codrive::RunControl;
use crate::frames::{self, Frame, Locus, Page, allowed_origin};
use crate::marks::{self, Image};
use crate::policy::{self, RequestPolicy};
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
/// Most frames of other origins one observation reads.
const MAX_FRAMES: usize = 16;
/// How long the frames of one observation may take, all together.
const FRAMES_WITHIN: Duration = Duration::from_secs(2);
/// The origin of a document that has none of its own, such as `about:srcdoc`.
const NO_ORIGIN: &str = "null";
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
    /// Holds the left button down from one point of the viewport to another.
    Drag,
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
    /// `e<N>`, or `f<N>e<N>` in a frame of another origin, the same for the same element in every
    /// observation of its document.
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
    /// Origins of the frames it did not read: hidden, tiny, a captcha's, one that did not answer
    /// in time, or past the most it reads.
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
    /// What an op at a point of the viewport passes back, so one on a page that navigated,
    /// scrolled or changed its size is refused.
    #[serde(default)]
    pub view_guard: String,
    pub elements: Vec<Element>,
    /// The text in view, in reading order and within a budget, then that of each frame of
    /// another origin after a line that names it.
    pub text: String,
    /// The frames of other origins it read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<Frame>,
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

/// The last scan of the page and of each frame by its number.
pub(crate) type Scans = HashMap<Option<u64>, u64>;

impl Observation {
    /// The origin of the document that holds element `id`: the page's, or that of a frame it read.
    pub fn origin_of(&self, id: &str) -> String {
        let number = frames::parted(id).0;
        let frame = number.map(frames::frame_id);
        match self
            .frames
            .iter()
            .find(|read| Some(&read.id) == frame.as_ref())
        {
            Some(frame) => frame.origin.clone(),
            None => Url::parse(&self.url)
                .map(|url| url.origin().ascii_serialization())
                .unwrap_or_default(),
        }
    }
}

/// What an observation keeps past its bound on elements, and what it tells of an earlier
/// observation of the same document.
#[derive(Default)]
pub(crate) struct Lens<'a> {
    /// Keeps every element whose label starts with this, ignoring case, so a match by label sees
    /// them all.
    pub label: Option<&'a str>,
    /// An earlier observation's [`Membership::scans`] and elements.
    pub since: Option<(&'a Scans, &'a [Element])>,
    /// The origins a frame may be of for the observation to read it, any when `None`.
    pub origins: Option<&'a [String]>,
    /// Leaves out the frames it would not let load.
    pub policy: Option<&'a dyn RequestPolicy>,
}

/// How an observation's elements stand against an earlier one's, which its bound on elements
/// alone does not tell.
#[derive(Debug, Default)]
pub(crate) struct Membership {
    /// Numbers the observation among those of the page, and of each frame by its number.
    pub scans: Scans,
    /// The earlier observation's elements still on the page that this one left out, or in a frame
    /// it did not read.
    pub unlisted: Vec<String>,
    /// This observation's elements the page already had at the earlier one.
    pub seen: Vec<String>,
}

/// An observation, how it stands against an earlier one, and the documents it read.
pub(crate) struct Observed {
    pub observation: Observation,
    pub membership: Membership,
    pub loci: Vec<Locus>,
}

/// A frame of another origin the agent script found, for a script of its own to read.
#[derive(Debug, Clone, Deserialize)]
struct Inner {
    /// Its element's id.
    id: String,
    /// The origin its element names, which its document may have left.
    origin: String,
    area: f64,
    in_viewport: bool,
}

/// What the agent script's `observe` answers.
#[derive(Deserialize)]
struct Scan {
    doc: String,
    url: String,
    origin: String,
    title: String,
    viewport: Viewport,
    elements: Vec<Element>,
    text: String,
    left_out: LeftOut,
    challenge: Option<Challenge>,
    frames: Vec<Inner>,
    /// Whether the document is a captcha's, which nothing reads.
    barred: bool,
    scan: u64,
    unlisted: Vec<String>,
    seen: Vec<String>,
}

impl Scan {
    fn page(&self) -> Page {
        Page {
            doc: self.doc.clone(),
            url: self.url.clone(),
            width: self.viewport.width,
            height: self.viewport.height,
            scroll_x: self.viewport.scroll_x,
            scroll_y: self.viewport.scroll_y,
        }
    }
}

/// A document and what its scan found.
struct Reading {
    locus: Locus,
    scan: Scan,
}

/// Why an observation leaves a frame out.
enum Unread {
    /// It is a captcha's, or of an origin the observation may not read.
    Barred {
        origin: String,
        challenge: Option<Challenge>,
    },
    /// It went, or its script failed.
    Failed,
}

/// The documents of a page an observation read, the page first.
struct Read {
    readings: Vec<Reading>,
    /// The frames it left out though they show: each the number of the frame it is in and its
    /// element's id there.
    unread: Vec<(Option<u64>, String)>,
    /// The origins of every frame it left out.
    left_out: Vec<String>,
}

/// Calls `method` of the agent script in document `locus` with `args`, awaiting a promise. The
/// world, and with it every id, lasts until the document goes.
pub(crate) async fn call(
    browser: &Browser,
    locus: &Locus,
    method: &str,
    args: Value,
) -> Result<Value, BrowserError> {
    invoke(browser, locus, method, args, true)
        .await
        .map(|mut result| result["value"].take())
}

/// What `method` of the agent script answers as a remote object, such as the element it found.
pub(crate) async fn call_for_object(
    browser: &Browser,
    locus: &Locus,
    method: &str,
    args: Value,
) -> Result<Value, BrowserError> {
    invoke(browser, locus, method, args, false).await
}

async fn invoke(
    browser: &Browser,
    locus: &Locus,
    method: &str,
    args: Value,
    by_value: bool,
) -> Result<Value, BrowserError> {
    let session = Some(locus.session.as_str());
    let world = browser
        .cdp
        .call(
            "Page.createIsolatedWorld",
            json!({ "frameId": locus.frame, "worldName": WORLD }),
            session,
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
            session,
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

/// The guard of what document `doc` at `url` shows: it changes when the page navigates, scrolls
/// or changes its size, which moves what lies at a point of the viewport.
pub(crate) fn view_guard(page: &Page) -> String {
    let mut hasher = DefaultHasher::new();
    (
        &page.doc,
        &page.url,
        page.width,
        page.height,
        page.scroll_x,
        page.scroll_y,
    )
        .hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Observes tab `tab`, with the marked viewport when `marks` and a crop of each element `crops`
/// names, reading only frames of `origins` when given.
pub(crate) async fn observe(
    browser: &Browser,
    tab: &str,
    marks: bool,
    crops: &[String],
    lens: &Lens<'_>,
) -> Result<Observation, BrowserError> {
    observing(browser, tab, marks, crops, lens)
        .await
        .map(|observed| observed.observation)
}

/// Observes tab `tab` through `lens`.
pub(crate) async fn observe_through(
    browser: &Browser,
    tab: &str,
    lens: &Lens<'_>,
) -> Result<Observed, BrowserError> {
    let policy = browser.with_tab(tab, |tab| tab.policy().cloned()).flatten();
    let lens = Lens {
        policy: policy.as_deref(),
        ..*lens
    };
    observing(browser, tab, false, &[], &lens).await
}

/// Runs the agent script's `observe` in document `locus`, last read as frame number `number`.
async fn scan(
    browser: &Browser,
    locus: &Locus,
    number: Option<u64>,
    lens: &Lens<'_>,
) -> Result<Scan, BrowserError> {
    let (since, known) = lens.since.map_or((None, Vec::new()), |(scans, elements)| {
        let known: Vec<&str> = elements
            .iter()
            .map(|element| frames::parted(&element.id))
            .filter(|(within, _)| *within == number)
            .map(|(_, id)| id)
            .collect();
        (scans.get(&number), known)
    });
    let config = json!({
        "maxText": MAX_TEXT_CHARS,
        "maxNodes": MAX_NODES,
        "maxElements": MAX_ELEMENTS,
        "label": lens.label,
        "since": since,
        "known": known,
        "view": locus.view(),
    });
    let scan = call(browser, locus, "observe", json!([config])).await?;
    serde_json::from_value(scan).map_err(|error| BrowserError::Page(error.to_string()))
}

/// Reads frame `inner` of the document `holder` read.
async fn read_frame(
    browser: &Browser,
    tab: &str,
    holder: &Reading,
    inner: &Inner,
    lens: &Lens<'_>,
) -> Result<Reading, Unread> {
    let read = async {
        let mut locus = frames::enter(browser, tab, &holder.locus, &inner.id).await?;
        let last = browser
            .with_tab(tab, |tab| tab.read_frames.number_of(&locus.frame))
            .flatten();
        // A number no document has, so the script tells nothing of an earlier one.
        let mut scan = scan(browser, &locus, Some(last.unwrap_or_default()), lens).await?;
        if scan.origin == NO_ORIGIN {
            scan.origin.clone_from(&holder.scan.origin);
        }
        let blocked = |policy| policy::refusal(policy, &scan.url).is_some();
        let refused = lens
            .origins
            .is_some_and(|origins| !allowed_origin(&scan.origin, origins))
            || lens.policy.is_some_and(blocked);
        if scan.barred || refused {
            return Ok(Err(Unread::Barred {
                origin: scan.origin,
                challenge: scan.challenge.filter(|_| scan.barred),
            }));
        }
        locus.number = browser.with_tab(tab, |state| {
            state
                .read_frames
                .number(&locus.frame, &scan.doc, holder.locus.number, &inner.id)
        });
        if locus.number != last {
            scan.unlisted.clear();
            scan.seen.clear();
        }
        Ok::<_, BrowserError>(Ok(Reading { locus, scan }))
    };
    read.await.unwrap_or_else(|error| {
        tracing::debug!(%error, tab, origin = inner.origin, "an observation leaves out a frame");
        Err(Unread::Failed)
    })
}

/// Reads the page of tab `tab` through `lens`, then its frames of other origins level by level,
/// within [`FRAMES_WITHIN`]: those in view first, then the largest, at most [`MAX_FRAMES`].
async fn read(browser: &Browser, tab: &str, lens: &Lens<'_>) -> Result<Read, BrowserError> {
    let locus = Locus::page(browser, tab)?;
    let scan = scan(browser, &locus, None, lens).await?;
    let deadline = Instant::now() + FRAMES_WITHIN;
    let mut read = Read {
        left_out: scan.left_out.frames.clone(),
        readings: vec![Reading { locus, scan }],
        unread: Vec::new(),
    };
    let mut level = 0..1;
    while !level.is_empty() {
        let mut inners: Vec<(usize, Inner)> = level
            .clone()
            .flat_map(|holder| {
                let inners = read.readings[holder].scan.frames.iter().cloned();
                inners.map(move |inner| (holder, inner))
            })
            .collect();
        inners.sort_by(|(_, a), (_, b)| {
            (b.in_viewport.cmp(&a.in_viewport)).then(b.area.total_cmp(&a.area))
        });
        let room = MAX_FRAMES + 1 - read.readings.len();
        let past = inners.split_off(room.min(inners.len()));
        let answers = future::join_all(inners.iter().map(|(holder, inner)| {
            let reading = read_frame(browser, tab, &read.readings[*holder], inner, lens);
            time::timeout_at(deadline, reading)
        }))
        .await;
        let answers = inners.into_iter().zip(answers.into_iter().map(Some));
        let next = read.readings.len();
        for ((holder, inner), answer) in answers.chain(past.into_iter().map(|inner| (inner, None)))
        {
            let origin = match answer {
                Some(Ok(Ok(reading))) => {
                    read.left_out
                        .extend_from_slice(&reading.scan.left_out.frames);
                    read.readings.push(reading);
                    continue;
                }
                Some(Ok(Err(Unread::Barred { origin, challenge }))) => {
                    let page = &mut read.readings[0].scan;
                    page.challenge = page.challenge.or(challenge);
                    origin
                }
                Some(Ok(Err(Unread::Failed)) | Err(_)) | None => inner.origin,
            };
            read.left_out.push(origin);
            read.unread
                .push((read.readings[holder].locus.number, inner.id));
        }
        level = next..read.readings.len();
    }
    Ok(read)
}

/// The first `room` of `elements`, those of each document in turn, with the ones in view before
/// the others and every one whose label starts with `label` kept past it: the kept ones in their
/// order, and the ids of the others.
fn keep(elements: Vec<Element>, room: usize, label: Option<&str>) -> (Vec<Element>, Vec<String>) {
    let wanted = label
        .map(|label| label.trim().to_lowercase())
        .filter(|label| !label.is_empty());
    let mut order: Vec<usize> = (0..elements.len()).collect();
    order.sort_by_key(|index| !elements[*index].in_viewport);
    let first: HashSet<usize> = order.into_iter().take(room).collect();
    let (kept, cut): (Vec<_>, Vec<_>) =
        elements
            .into_iter()
            .enumerate()
            .partition(|(index, element)| {
                first.contains(index)
                    || wanted
                        .as_ref()
                        .is_some_and(|wanted| element.label.to_lowercase().starts_with(wanted))
            });
    (
        kept.into_iter().map(|(_, element)| element).collect(),
        cut.into_iter().map(|(_, element)| element.id).collect(),
    )
}

/// `text` within what `spent` leaves of the characters an observation reads, and how many it
/// leaves out.
fn within_budget(text: String, spent: usize) -> (String, usize) {
    let length = text.chars().count();
    let room = MAX_TEXT_CHARS.saturating_sub(spent);
    match length <= room {
        true => (text, 0),
        false => (text.chars().take(room).collect(), length - room),
    }
}

/// One observation of tab `tab` out of the documents `read` of it.
fn merged(
    browser: &Browser,
    tab: &str,
    read: Read,
    lens: &Lens<'_>,
) -> Result<Observed, BrowserError> {
    let Read {
        readings,
        unread,
        left_out,
    } = read;
    let mut membership = Membership::default();
    let mut loci = Vec::with_capacity(readings.len());
    let mut elements = Vec::new();
    let mut observation = blank(browser, tab)?;
    let mut spent = 0;
    for Reading { locus, scan } in readings {
        let page = scan.page();
        membership.scans.insert(locus.number, scan.scan);
        let own = |ids: Vec<String>| ids.into_iter().map(|id| locus.qualified(&id));
        membership.unlisted.extend(own(scan.unlisted));
        membership.seen.extend(own(scan.seen));
        for mut element in scan.elements {
            element.id = locus.qualified(&element.id);
            element.guard = guard(&scan.doc, &scan.url, &element);
            element.bbox = locus.place.boxed(element.bbox);
            elements.push(element);
        }
        let (text, cut) = within_budget(scan.text, spent);
        spent += text.chars().count();
        observation.left_out.elements += scan.left_out.elements;
        observation.left_out.text_chars += scan.left_out.text_chars + cut;
        observation.left_out.scan_cut |= scan.left_out.scan_cut;
        observation.challenge = observation.challenge.or(scan.challenge);
        match locus.number {
            Some(number) => {
                let frame = Frame {
                    id: frames::frame_id(number),
                    url: scan.url,
                    origin: scan.origin,
                };
                if !text.is_empty() {
                    if !observation.text.is_empty() {
                        observation.text.push('\n');
                    }
                    let line = format!("[frame {} {}]\n{text}", frame.id, frame.origin);
                    observation.text.push_str(&line);
                }
                observation.frames.push(frame);
            }
            None => {
                observation.page_key = page_key(&page.doc, &page.url);
                observation.view_guard = view_guard(&page);
                observation.url = scan.url;
                observation.title = scan.title;
                observation.viewport = scan.viewport;
                observation.left_out.behind_modal = scan.left_out.behind_modal;
                observation.text = text;
            }
        }
        loci.push(locus);
    }
    let (kept, cut) = keep(elements, MAX_ELEMENTS, lens.label);
    observation.elements = kept;
    observation.left_out.elements += cut.len();
    observation.left_out.frames = left_out
        .into_iter()
        .filter(|origin| !origin.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    membership.unlisted.extend(cut);
    if let Some((_, earlier)) = lens.since.filter(|_| !unread.is_empty()) {
        let hidden = browser.with_tab(tab, |tab| {
            let under = |id: &str| {
                frames::parted(id)
                    .0
                    .is_some_and(|number| tab.read_frames.under(number, &unread))
            };
            let hidden = earlier.iter().filter(|element| under(&element.id));
            hidden.map(|element| element.id.clone()).collect::<Vec<_>>()
        });
        membership.unlisted.extend(hidden.unwrap_or_default());
    }
    Ok(Observed {
        observation,
        membership,
        loci,
    })
}

async fn observing(
    browser: &Browser,
    tab: &str,
    marks: bool,
    crops: &[String],
    lens: &Lens<'_>,
) -> Result<Observed, BrowserError> {
    if crops.len() > MAX_CROPS {
        return Err(BrowserError::Refused(format!(
            "{TOO_MANY_CROPS}: at most {MAX_CROPS}"
        )));
    }
    let Some(read) = browser
        .unless_dialog(tab, Box::pin(read(browser, tab, lens)))
        .await
    else {
        return Ok(Observed {
            observation: blank(browser, tab)?,
            membership: Membership::default(),
            loci: Vec::new(),
        });
    };
    let mut observed = merged(browser, tab, read?, lens)?;
    let observation = &mut observed.observation;
    let viewport = observation.viewport;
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
    Ok(observed)
}

/// Whether tab `tab` still shows the page `key` names, so the captures before show that page.
async fn same_page(browser: &Browser, tab: &str, key: &str) -> bool {
    let Ok(locus) = Locus::page(browser, tab) else {
        return false;
    };
    frames::page(browser, &locus)
        .await
        .is_ok_and(|page| page_key(&page.doc, &page.url) == key)
}

/// An observation of tab `tab` that read nothing: where it is, and the dialog that pauses it.
fn blank(browser: &Browser, tab: &str) -> Result<Observation, BrowserError> {
    browser
        .with_tab(tab, |state| Observation {
            tab: tab.to_owned(),
            url: state.url.clone(),
            title: state.title.clone(),
            page_key: String::new(),
            viewport: Viewport::default(),
            view_guard: String::new(),
            frames: Vec::new(),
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
    use test_case::test_case;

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

    fn viewed() -> Page {
        Page {
            doc: DOC.to_owned(),
            url: URL.to_owned(),
            width: 800,
            height: 600,
            scroll_x: 0,
            scroll_y: 0,
        }
    }

    #[test_case(Page { doc: RELOADED_DOC.to_owned(), ..viewed() } ; "reloaded")]
    #[test_case(Page { width: 801, ..viewed() } ; "resized")]
    #[test_case(Page { scroll_y: 1, ..viewed() } ; "scrolled")]
    fn the_view_guard_breaks_once_points_show_something_else(now: Page) {
        assert_ne!(view_guard(&now), view_guard(&viewed()));
    }

    #[test_case("e3", "https://shop.test" ; "of_the_page")]
    #[test_case("f1e3", "https://pay.test" ; "of_a_frame")]
    fn an_element_is_of_the_origin_of_its_document(id: &str, origin: &str) {
        let observation: Observation = serde_json::from_value(json!({
            "tab": "tab_cart", "url": URL, "title": "Cart", "page_key": "k", "viewport": Viewport::default(),
            "elements": [], "text": "", "left_out": LeftOut::default(), "challenge": null, "dialog": null,
            "frames": [{ "id": "f1", "url": "https://pay.test/card", "origin": "https://pay.test" }],
            "untrusted": true,
        }))
        .unwrap();

        assert_eq!(observation.origin_of(id), origin);
    }

    fn listed(id: &str, label: &str, in_viewport: bool) -> Element {
        Element {
            id: id.to_owned(),
            label: label.to_owned(),
            in_viewport,
            ..element()
        }
    }

    #[test_case(3, None, &["e1", "f1e1", "f2e1"] ; "those_in_view_before_the_others")]
    #[test_case(4, None, &["e1", "e2", "f1e1", "f2e1"] ; "the_page_before_its_frames")]
    #[test_case(1, Some(" clo"), &["e1", "f1e2"] ; "every_match_of_a_label")]
    fn elements_past_the_bound_are_left_out(room: usize, label: Option<&str>, kept: &[&str]) {
        let elements = vec![
            listed("e1", "Save", true),
            listed("e2", "Send", false),
            listed("f1e1", "Buy", true),
            listed("f1e2", "Close", false),
            listed("f2e1", "Play", true),
        ];
        let all: BTreeSet<_> = elements.iter().map(|element| element.id.clone()).collect();

        let (listed, cut) = keep(elements, room, label);

        let listed: Vec<_> = listed.into_iter().map(|element| element.id).collect();
        assert_eq!(listed, kept);
        assert_eq!(listed.into_iter().chain(cut).collect::<BTreeSet<_>>(), all);
    }

    #[test_case(0, MAX_TEXT_CHARS, 1 ; "the_page_alone")]
    #[test_case(MAX_TEXT_CHARS - 5, 5, MAX_TEXT_CHARS - 4 ; "after_what_the_page_spent")]
    #[test_case(MAX_TEXT_CHARS, 0, MAX_TEXT_CHARS + 1 ; "nothing_left")]
    fn text_stays_within_the_budget(spent: usize, read: usize, cut: usize) {
        let text = "\u{e9}".repeat(MAX_TEXT_CHARS + 1);

        let (kept, left_out) = within_budget(text, spent);

        assert_eq!((kept.chars().count(), left_out), (read, cut));
    }
}
