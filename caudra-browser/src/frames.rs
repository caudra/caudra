//! The frames of a page that its own agent script cannot read into, since they are of another
//! origin. Each takes an agent script of its own, in its renderer's session when it is of another
//! site, and what it measures is mapped to the top viewport from where its `<iframe>` lies there.

use std::time::Duration;

use futures_util::future;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time;
use url::Url;

use crate::BrowserError;
use crate::child::ChildKind;
use crate::observe;
use crate::tabs::Browser;

pub const FRAME_GONE: &str = "the frame navigated or left the page since; observe again";
pub const FRAME_SILENT: &str = "the frame does not answer; observe again once it does";
/// How long a frame may take to answer what an op asks of it.
const FRAME_DEADLINE: Duration = Duration::from_secs(5);
const FRAME_PREFIX: char = 'f';
const ELEMENT_PREFIX: char = 'e';

/// Left, top, right and bottom.
pub(crate) type Edges = [f64; 4];

/// A frame an observation read, whose elements have ids that start with `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    /// `f<N>`, which names the frame's document: another one it loads gets another id.
    pub id: String,
    pub url: String,
    pub origin: String,
}

/// Where a document's coordinates lie in others: `[x, y]` there is `origin + x * across + y *
/// down`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Place {
    across: [f64; 2],
    down: [f64; 2],
    origin: [f64; 2],
}

impl Place {
    /// Where the page itself lies in the top viewport.
    const TOP: Self = Self {
        across: [1.0, 0.0],
        down: [0.0, 1.0],
        origin: [0.0, 0.0],
    };

    pub(crate) fn point(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        [0, 1].map(|axis| self.origin[axis] + x * self.across[axis] + y * self.down[axis])
    }

    /// The point of the document that lies at `point`.
    pub(crate) fn inside(&self, point: [f64; 2]) -> [f64; 2] {
        let [x, y] = [0, 1].map(|axis| point[axis] - self.origin[axis]);
        let area = self.across[0] * self.down[1] - self.across[1] * self.down[0];
        [
            (x * self.down[1] - y * self.down[0]) / area,
            (y * self.across[0] - x * self.across[1]) / area,
        ]
    }

    /// This place within a document that itself lies at `outer`.
    fn within(&self, outer: &Self) -> Self {
        let origin = outer.point(self.origin);
        let vector = |vector: [f64; 2]| {
            let end = outer.point(vector);
            [0, 1].map(|axis| end[axis] - outer.origin[axis])
        };
        Self {
            across: vector(self.across),
            down: vector(self.down),
            origin,
        }
    }

    /// `x`, `y`, width and height of what surrounds box `bounds` of the document.
    pub(crate) fn boxed(&self, bounds: [i64; 4]) -> [i64; 4] {
        if *self == Self::TOP {
            return bounds;
        }
        let [x, y, width, height] = bounds.map(|side| side as f64);
        let [left, top, right, bottom] =
            surrounding([x, y, x + width, y + height], |corner| self.point(corner));
        [left, top, right - left, bottom - top].map(|side| side.round() as i64)
    }
}

/// The edges around `edges` once `map` moved its corners.
fn surrounding([left, top, right, bottom]: Edges, map: impl Fn([f64; 2]) -> [f64; 2]) -> Edges {
    let corners = [[left, top], [right, top], [left, bottom], [right, bottom]].map(map);
    let side = |axis: usize, pick: fn(f64, f64) -> f64, from: f64| {
        corners.iter().map(|corner| corner[axis]).fold(from, pick)
    };
    [
        side(0, f64::min, f64::INFINITY),
        side(1, f64::min, f64::INFINITY),
        side(0, f64::max, f64::NEG_INFINITY),
        side(1, f64::max, f64::NEG_INFINITY),
    ]
}

fn overlap(a: Edges, b: Edges) -> Edges {
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}

/// A document the agent script runs in: a tab's page, or a frame of it.
#[derive(Debug, Clone)]
pub(crate) struct Locus {
    pub session: String,
    pub frame: String,
    /// The frame's number, `None` for the page.
    pub number: Option<u64>,
    /// Where the document lies in the top viewport.
    pub place: Place,
    /// Where the topmost document of `session`'s renderer lies, from which Chromium measures
    /// boxes there.
    root: Place,
    /// What the document's ancestors let show of it, in the top viewport: `None` for the page,
    /// which shows its whole viewport.
    shows: Option<Edges>,
    /// The document the frame is in, and the id its script gave the frame's element.
    pub holder: Option<Box<(Self, String)>>,
}

impl Locus {
    pub(crate) fn page(browser: &Browser, tab: &str) -> Result<Self, BrowserError> {
        Ok(Self {
            session: browser.session_of(tab)?,
            frame: browser.target_of(tab)?,
            number: None,
            place: Place::TOP,
            root: Place::TOP,
            shows: None,
            holder: None,
        })
    }

    /// What of the document shows, in its own coordinates, for the agent script to clip to its
    /// viewport.
    pub(crate) fn view(&self) -> Option<Edges> {
        self.shows
            .map(|shows| surrounding(shows, |corner| self.place.inside(corner)))
    }

    /// Whether the document is a frame's rather than the page.
    pub(crate) fn framed(&self) -> bool {
        self.holder.is_some()
    }

    /// `id` as the document's script gave it, in the form that names it in the tab.
    pub(crate) fn qualified(&self, id: &str) -> String {
        qualified(self.number, id)
    }
}

fn qualified(number: Option<u64>, id: &str) -> String {
    match number {
        Some(number) => format!("{FRAME_PREFIX}{number}{id}"),
        None => id.to_owned(),
    }
}

/// The frame number and the script's own id in element id `id`, such as `f1e3`.
pub(crate) fn parted(id: &str) -> (Option<u64>, &str) {
    id.strip_prefix(FRAME_PREFIX)
        .and_then(|rest| {
            let (number, _) = rest.split_once(ELEMENT_PREFIX)?;
            Some((Some(number.parse().ok()?), &rest[number.len()..]))
        })
        .unwrap_or((None, id))
}

/// The frame number that frame id `id` names, such as `f1`.
pub(crate) fn numbered(id: &str) -> Option<u64> {
    id.strip_prefix(FRAME_PREFIX)?.parse().ok()
}

/// The id of frame number `number`.
pub(crate) fn frame_id(number: u64) -> String {
    qualified(Some(number), "")
}

/// Whether origin or URL `url` is of one of `allowed`, each an origin such as
/// `https://example.com`.
pub fn allowed_origin(url: &str, allowed: &[String]) -> bool {
    let origin = |url: &str| Url::parse(url).ok().map(|url| url.origin());
    let Some(page) = origin(url).filter(url::Origin::is_tuple) else {
        return false;
    };
    allowed
        .iter()
        .any(|allowed| origin(allowed).as_ref() == Some(&page))
}

/// A frame's document as an observation found it.
#[derive(Debug, Clone, PartialEq)]
struct Known {
    number: u64,
    frame: String,
    /// The agent script's name for the document.
    doc: String,
    /// The number of the frame it is in, `None` for the page.
    parent: Option<u64>,
    /// The id the parent's script gave its element.
    element: String,
}

/// The frames of a tab's page that observations read.
#[derive(Debug, Default)]
pub(crate) struct Frames {
    /// The last number given, which no later document of the tab gets again.
    last: u64,
    known: Vec<Known>,
}

impl Frames {
    /// Forgets the frames of a page the tab left.
    pub(crate) fn clear(&mut self) {
        self.known.clear();
    }

    /// The number of document `doc` in frame `frame`, whose element is `element` in frame number
    /// `parent` or the page: the one it has, or a new one when the frame loaded another document.
    pub(crate) fn number(
        &mut self,
        frame: &str,
        doc: &str,
        parent: Option<u64>,
        element: &str,
    ) -> u64 {
        if let Some(known) = self
            .known
            .iter_mut()
            .find(|known| known.frame == frame && known.doc == doc)
        {
            known.parent = parent;
            element.clone_into(&mut known.element);
            return known.number;
        }
        self.known.retain(|known| known.frame != frame);
        self.last += 1;
        self.known.push(Known {
            number: self.last,
            frame: frame.to_owned(),
            doc: doc.to_owned(),
            parent,
            element: element.to_owned(),
        });
        self.last
    }

    /// The number of the document last read in frame `frame`.
    pub(crate) fn number_of(&self, frame: &str) -> Option<u64> {
        self.known
            .iter()
            .find(|known| known.frame == frame)
            .map(|known| known.number)
    }

    fn find(&self, number: u64) -> Option<&Known> {
        self.known.iter().find(|known| known.number == number)
    }

    /// The frames from the page down to frame number `number`, itself last.
    fn path(&self, number: u64) -> Option<Vec<Known>> {
        let mut path = vec![self.find(number)?.clone()];
        while let Some(parent) = path.last().and_then(|known| known.parent) {
            path.push(self.find(parent)?.clone());
        }
        path.reverse();
        Some(path)
    }

    /// Whether frame number `number` is one of `unread`, or in one: each the frame number it is
    /// in and its element's id there.
    pub(crate) fn under(&self, number: u64, unread: &[(Option<u64>, String)]) -> bool {
        self.path(number).is_some_and(|path| {
            path.iter().any(|known| {
                unread
                    .iter()
                    .any(|(parent, element)| known.parent == *parent && known.element == *element)
            })
        })
    }
}

/// `call` to a frame's renderer, which a frame that went or hangs ends in the agent's words.
pub(crate) async fn answering<T>(
    call: impl Future<Output = Result<T, BrowserError>>,
) -> Result<T, BrowserError> {
    match time::timeout(FRAME_DEADLINE, call).await {
        Ok(Err(BrowserError::Cdp(crate::CdpError::Protocol(error)))) => {
            tracing::debug!(error, "a frame went while the agent acted in it");
            Err(BrowserError::Refused(FRAME_GONE.to_owned()))
        }
        Ok(answer) => answer,
        Err(_) => Err(BrowserError::Refused(FRAME_SILENT.to_owned())),
    }
}

/// The document in the frame that element `element` of `holder` shows, where it lies now.
pub(crate) async fn enter(
    browser: &Browser,
    tab: &str,
    holder: &Locus,
    element: &str,
) -> Result<Locus, BrowserError> {
    let gone = || BrowserError::Refused(FRAME_GONE.to_owned());
    let found = observe::call_for_object(browser, holder, "element", json!([element])).await?;
    let node = json!({ "objectId": found["objectId"].as_str().ok_or_else(gone)? });
    let session = Some(holder.session.as_str());
    let (node, measured, shows) = future::try_join3(
        async {
            let described = browser.cdp.call("DOM.describeNode", node.clone(), session);
            described.await.map_err(BrowserError::from)
        },
        async {
            let measured = browser.cdp.call("DOM.getBoxModel", node.clone(), session);
            measured.await.map_err(BrowserError::from)
        },
        async {
            Ok(match holder.shows {
                Some(shows) => shows,
                None => page(browser, holder).await?.edges(),
            })
        },
    )
    .await?;
    let frame = node["node"]["frameId"].as_str().ok_or_else(gone)?;
    let (place, [width, height]) = placed(&measured["model"]).ok_or_else(gone)?;
    let place = place.within(&holder.root);
    let session = browser
        .with_tab(tab, |tab| tab.session_of_frame(frame).map(str::to_owned))
        .flatten();
    let bounds = surrounding([0.0, 0.0, width, height], |corner| place.point(corner));
    Ok(Locus {
        root: match session {
            Some(_) => place,
            None => holder.root,
        },
        session: session.unwrap_or_else(|| holder.session.clone()),
        frame: frame.to_owned(),
        number: None,
        place,
        shows: Some(overlap(shows, bounds)),
        holder: Some(Box::new((holder.clone(), element.to_owned()))),
    })
}

/// Where the content of the element lies whose `DOM.getBoxModel` answered `model`, and the size
/// it has there: that of the frame's viewport.
fn placed(model: &Value) -> Option<(Place, [f64; 2])> {
    let corners = |quad: &str| -> Option<[[f64; 2]; 3]> {
        let sides: Vec<f64> = model[quad]
            .as_array()?
            .iter()
            .filter_map(Value::as_f64)
            .collect();
        let corner = |at: usize| Some([*sides.get(at)?, *sides.get(at + 1)?]);
        Some([corner(0)?, corner(2)?, corner(6)?])
    };
    let length = |from: [f64; 2], to: [f64; 2]| (to[0] - from[0]).hypot(to[1] - from[1]);
    let (content, border) = (corners("content")?, corners("border")?);
    // Transforms scale both boxes alike, so their ratio gives the content's size before them.
    let side = |end: usize, size: &str| {
        let ratio = length(content[0], content[end]) / length(border[0], border[end]);
        model[size].as_f64().map(|size| (size * ratio).round())
    };
    let size = [side(1, "width")?, side(2, "height")?];
    let axis =
        |end: usize, size: f64| [0, 1].map(|axis| (content[end][axis] - content[0][axis]) / size);
    let place = Place {
        across: axis(1, size[0]),
        down: axis(2, size[1]),
        origin: content[0],
    };
    let flat = place.across[0] * place.down[1] - place.across[1] * place.down[0] == 0.0;
    (size.iter().all(|side| *side >= 1.0) && !flat).then_some((place, size))
}

/// Frame number `number` of tab `tab` where it lies now, refused once it navigated or went.
pub(crate) async fn locate(
    browser: &Browser,
    tab: &str,
    number: u64,
) -> Result<Locus, BrowserError> {
    let gone = || BrowserError::Refused(FRAME_GONE.to_owned());
    let path = browser
        .with_tab(tab, |tab| tab.read_frames.path(number))
        .flatten()
        .ok_or_else(gone)?;
    let mut locus = Locus::page(browser, tab)?;
    for step in path {
        locus = enter(browser, tab, &locus, &step.element).await?;
        locus.number = Some(step.number);
        if locus.frame != step.frame || admitted(browser, tab, &locus).await?.doc != step.doc {
            return Err(gone());
        }
    }
    Ok(locus)
}

/// The document of frame `locus`, refused when the policy tab `tab` is held to would not let it
/// load: one from before the policy, or from the time the user controlled the tab.
pub(crate) async fn admitted(
    browser: &Browser,
    tab: &str,
    locus: &Locus,
) -> Result<Page, BrowserError> {
    let page = page(browser, locus).await?;
    match browser.refusal(tab, &page.url) {
        Some(reason) => Err(BrowserError::Refused(reason)),
        None => Ok(page),
    }
}

/// A document as it stands: its name, its URL, and what of it shows.
#[derive(Debug, Deserialize)]
pub(crate) struct Page {
    pub doc: String,
    pub url: String,
    pub width: i64,
    pub height: i64,
    pub scroll_x: i64,
    pub scroll_y: i64,
}

impl Page {
    fn edges(&self) -> Edges {
        [0.0, 0.0, self.width as f64, self.height as f64]
    }
}

pub(crate) async fn page(browser: &Browser, locus: &Locus) -> Result<Page, BrowserError> {
    let page = observe::call(browser, locus, "page", json!([])).await?;
    serde_json::from_value(page).map_err(|error| BrowserError::Page(error.to_string()))
}

impl crate::tabs::Tab {
    /// The target `session` is attached to: the page, or a frame of another site.
    pub(crate) fn target_of_session(&self, session: &str) -> &str {
        self.children
            .get(session)
            .map_or(&self.target, |child| &child.target)
    }

    /// The session of frame `frame`'s own renderer, `None` when it shares its parent's.
    fn session_of_frame(&self, frame: &str) -> Option<&str> {
        self.children
            .iter()
            .find(|(_, child)| child.kind == ChildKind::Frame && child.target == frame)
            .map(|(session, _)| session.as_str())
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const FRAME: &str = "FRAME";
    const INNER: &str = "INNER";
    const DOC: &str = "0011223344556677";
    const OTHER_DOC: &str = "8899aabbccddeeff";

    fn quad(left: f64, top: f64, width: f64, height: f64) -> Value {
        let (right, bottom) = (left + width, top + height);
        json!([left, top, right, top, right, bottom, left, bottom])
    }

    /// A 300x200 frame with a 5 px border and 7 px of padding, drawn at one and a half its size.
    fn scaled() -> Value {
        json!({
            "border": quad(100.0, 50.0, 486.0, 336.0),
            "content": quad(118.0, 68.0, 450.0, 300.0),
            "width": 324,
            "height": 224,
        })
    }

    #[test]
    fn a_frames_points_map_to_the_viewport_and_back() {
        let (place, size) = placed(&scaled()).unwrap();

        assert_eq!(size, [300.0, 200.0]);
        assert_eq!(place.point([10.0, 20.0]), [133.0, 98.0]);
        assert_eq!(place.inside([133.0, 98.0]), [10.0, 20.0]);
        assert_eq!(place.boxed([10, 20, 80, 20]), [133, 98, 120, 30]);
    }

    #[test]
    fn a_turned_frame_maps_through_its_turn() {
        let turned = json!({
            "border": [200, 0, 200, 100, 0, 100, 0, 0],
            "content": [200, 0, 200, 100, 0, 100, 0, 0],
            "width": 100,
            "height": 200,
        });

        let (place, _) = placed(&turned).unwrap();

        assert_eq!(place.point([10.0, 30.0]), [170.0, 10.0]);
        assert_eq!(place.inside([170.0, 10.0]), [10.0, 30.0]);
        assert_eq!(place.boxed([10, 30, 20, 40]), [130, 10, 40, 20]);
    }

    #[test]
    fn a_nested_frame_maps_through_the_frame_it_is_in() {
        let (outer, _) = placed(&scaled()).unwrap();
        let inner = Place {
            origin: [20.0, 40.0],
            ..Place::TOP
        };

        let place = inner.within(&outer);

        assert_eq!(place.point([4.0, 6.0]), outer.point([24.0, 46.0]));
    }

    #[test]
    fn a_frame_without_an_area_has_no_place() {
        let empty = json!({
            "border": quad(10.0, 10.0, 0.0, 0.0),
            "content": quad(10.0, 10.0, 0.0, 0.0),
            "width": 0,
            "height": 0,
        });

        assert_eq!(placed(&empty), None);
    }

    #[test_case("e12", None, "e12" ; "of_the_page")]
    #[test_case("f1e3", Some(1), "e3" ; "of_a_frame")]
    #[test_case("f1", None, "f1" ; "a_frame_alone")]
    #[test_case("fxe3", None, "fxe3" ; "no_number")]
    fn an_element_id_names_its_frame(id: &str, number: Option<u64>, own: &str) {
        assert_eq!(parted(id), (number, own));
    }

    #[test_case("f12", Some(12) ; "a_frame")]
    #[test_case("f1e3", None ; "an_element_in_one")]
    #[test_case("e3", None ; "an_element")]
    fn a_frame_id_names_its_number(id: &str, number: Option<u64>) {
        assert_eq!(numbered(id), number);
    }

    #[test_case("https://shop.test/cart", true ; "a_url_of_the_origin")]
    #[test_case("https://shop.test", true ; "the_origin")]
    #[test_case("https://ads.test", false ; "another_host")]
    #[test_case("http://shop.test", false ; "another_scheme")]
    #[test_case("about:blank", false ; "no_origin")]
    fn an_origin_is_allowed_by_name(url: &str, allowed: bool) {
        assert_eq!(
            allowed_origin(url, &["https://shop.test".to_owned()]),
            allowed
        );
    }

    #[test]
    fn a_frame_keeps_its_number_until_it_loads_another_document() {
        let mut frames = Frames::default();
        let first = frames.number(FRAME, DOC, None, "e1");
        let again = frames.number(FRAME, DOC, None, "e1");
        let loaded = frames.number(FRAME, OTHER_DOC, None, "e1");
        frames.clear();
        let after = frames.number(FRAME, DOC, None, "e1");

        assert_eq!((first, again, loaded, after), (1, 1, 2, 3));
        assert_eq!(frames.path(first), None);
    }

    #[test]
    fn a_frame_is_unread_with_the_one_it_is_in() {
        let mut frames = Frames::default();
        let outer = frames.number(FRAME, DOC, None, "e4");
        let inner = frames.number(INNER, OTHER_DOC, Some(outer), "e2");

        assert!(frames.under(inner, &[(None, "e4".to_owned())]));
        assert!(!frames.under(outer, &[(Some(outer), "e2".to_owned())]));
        assert!(!frames.under(inner, &[(None, "e2".to_owned())]));
    }
}
