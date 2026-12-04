//! One element of a drawing as its file holds it: the JSON object with every field in its order,
//! known or not, with typed reads of the fields the module works with, and the scene's elements
//! looked up by id.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Map, Number, Value, json};

use super::geometry::{Bounds, Point};
use super::linear;
use super::measure::{DEFAULT_FONT_FAMILY, DEFAULT_FONT_SIZE, Font, line_height};
use super::outline::{Form, Outline, Roundness, corner_radius};

pub const RECTANGLE: &str = "rectangle";
pub const ELLIPSE: &str = "ellipse";
pub const DIAMOND: &str = "diamond";
pub const TEXT: &str = "text";
pub const ARROW: &str = "arrow";
pub const LINE: &str = "line";
pub const FRAME: &str = "frame";
pub const MAGIC_FRAME: &str = "magicframe";
pub const FRAME_ID: &str = "frameId";
const INDEX: &str = "index";
pub const STICKY_NOTE: &str = "stickynote";
pub const ORBIT: &str = "orbit";
pub const INSIDE: &str = "inside";
pub const CENTER: &str = "center";
pub const MIDDLE: &str = "middle";
pub const LEFT: &str = "left";
pub const RIGHT: &str = "right";
pub const TOP: &str = "top";
pub const BOTTOM: &str = "bottom";

const ID_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";
const ID_LENGTH: usize = 21;
/// `randomInteger` draws below 2^31.
const RANDOM_INTEGER_BOUND: u32 = 1 << 31;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const STICKY_NOTE_CORNER_RATIO: f64 = 0.04;
const STICKY_NOTE_MAX_CORNER_RADIUS: f64 = 16.0;
const DEFAULT_STROKE_COLOR: &str = "#1e1e1e";
const DEFAULT_BACKGROUND_COLOR: &str = "transparent";
const DEFAULT_FILL_STYLE: &str = "solid";
const DEFAULT_STROKE_WIDTH: f64 = 2.0;
const DEFAULT_STROKE_STYLE: &str = "solid";
const DEFAULT_ROUGHNESS: f64 = 1.0;
const DEFAULT_OPACITY: f64 = 100.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum End {
    Start,
    End,
}

impl End {
    pub const BOTH: [Self; 2] = [Self::Start, Self::End];

    pub fn binding_key(self) -> &'static str {
        match self {
            Self::Start => "startBinding",
            Self::End => "endBinding",
        }
    }

    fn arrowhead_key(self) -> &'static str {
        match self {
            Self::Start => "startArrowhead",
            Self::End => "endArrowhead",
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::Start => Self::End,
            Self::End => Self::Start,
        }
    }

    /// The index of this end's point, counted from the end of the points for [`End::End`].
    pub fn point_index(self, from_end: usize) -> isize {
        match self {
            Self::Start => from_end as isize,
            Self::End => -1 - from_end as isize,
        }
    }
}

/// A `startBinding` or `endBinding` in this version's schema.
#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    pub element_id: String,
    pub mode: String,
    /// `None` when the file holds no valid pair, which `normalizeFixedPoint` reads as the center.
    pub fixed_point: Option<[f64; 2]>,
}

impl Binding {
    fn to_value(&self) -> Value {
        let mut binding = Map::new();
        binding.insert(
            "elementId".to_owned(),
            Value::String(self.element_id.clone()),
        );
        binding.insert("mode".to_owned(), Value::String(self.mode.clone()));
        if let Some(point) = self.fixed_point {
            binding.insert("fixedPoint".to_owned(), point_value(point));
        }
        Value::Object(binding)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Element(Map<String, Value>);

impl Element {
    pub fn from_map(map: Map<String, Value>) -> Self {
        Self(map)
    }

    pub fn as_map(&self) -> &Map<String, Value> {
        &self.0
    }

    pub fn as_map_mut(&mut self) -> &mut Map<String, Value> {
        &mut self.0
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }

    pub fn num(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Value::as_f64)
    }

    fn flag(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(Value::as_bool)
    }

    pub fn set(&mut self, key: &str, value: Value) {
        self.0.insert(key.to_owned(), value);
    }

    pub fn set_num(&mut self, key: &str, value: f64) {
        self.set(key, number(value));
    }

    pub fn id(&self) -> &str {
        self.str("id").unwrap_or_default()
    }

    pub fn kind(&self) -> &str {
        self.str("type").unwrap_or_default()
    }

    pub fn x(&self) -> f64 {
        self.num("x").unwrap_or_default()
    }

    pub fn y(&self) -> f64 {
        self.num("y").unwrap_or_default()
    }

    pub fn width(&self) -> f64 {
        self.num("width").unwrap_or_default()
    }

    pub fn height(&self) -> f64 {
        self.num("height").unwrap_or_default()
    }

    pub fn angle(&self) -> f64 {
        self.num("angle").unwrap_or_default()
    }

    pub fn stroke_width(&self) -> f64 {
        self.num("strokeWidth").unwrap_or(DEFAULT_STROKE_WIDTH)
    }

    pub fn is_deleted(&self) -> bool {
        self.flag("isDeleted").unwrap_or(false)
    }

    pub fn is_arrow(&self) -> bool {
        self.kind() == ARROW
    }

    pub fn is_linear(&self) -> bool {
        matches!(self.kind(), ARROW | LINE)
    }

    pub fn is_elbow(&self) -> bool {
        self.is_arrow() && self.flag("elbowed").unwrap_or(false)
    }

    pub fn is_round(&self) -> bool {
        self.get("roundness")
            .is_some_and(|roundness| !roundness.is_null())
    }

    pub fn container_id(&self) -> Option<&str> {
        self.str("containerId").filter(|id| !id.is_empty())
    }

    /// `boundElements` as `(id, type)` pairs.
    pub fn bound_elements(&self) -> Vec<(String, String)> {
        self.get("boundElements")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|bound| {
                Some((
                    bound.get("id")?.as_str()?.to_owned(),
                    bound.get("type")?.as_str()?.to_owned(),
                ))
            })
            .collect()
    }

    /// `getBoundTextElementId`: the first bound text.
    pub fn bound_text_id(&self) -> Option<String> {
        self.bound_elements()
            .into_iter()
            .find(|(_, kind)| kind == TEXT)
            .map(|(id, _)| id)
    }

    fn push_bound(&mut self, bound: Value) {
        let mut list = self
            .get("boundElements")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        list.push(bound);
        self.set("boundElements", Value::Array(list));
    }

    /// Adds a label the way `bindTextToContainer` does.
    pub fn push_bound_text(&mut self, id: &str) {
        self.push_bound(json!({ "type": TEXT, "id": id }));
    }

    /// Adds an arrow the way `applyBinding` does, once.
    pub fn push_bound_arrow(&mut self, id: &str) {
        if !self.bound_elements().iter().any(|(bound, _)| bound == id) {
            self.push_bound(json!({ "id": id, "type": ARROW }));
        }
    }

    pub fn remove_bound(&mut self, id: &str) {
        if let Some(Value::Array(list)) = self.0.get_mut("boundElements") {
            list.retain(|bound| bound.get("id").and_then(Value::as_str) != Some(id));
        }
    }

    pub fn binding(&self, end: End) -> Option<Binding> {
        let binding = self.get(end.binding_key())?.as_object()?;
        Some(Binding {
            element_id: binding.get("elementId")?.as_str()?.to_owned(),
            mode: binding
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or(ORBIT)
                .to_owned(),
            fixed_point: binding.get("fixedPoint").and_then(point_of),
        })
    }

    pub fn set_binding(&mut self, end: End, binding: Option<&Binding>) {
        self.set(
            end.binding_key(),
            binding.map_or(Value::Null, Binding::to_value),
        );
    }

    pub fn arrowhead(&self, end: End) -> Option<&str> {
        self.str(end.arrowhead_key())
    }

    pub fn points(&self) -> Vec<Point> {
        self.get("points")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(point_of)
            .collect()
    }

    /// Sets the points and, as `mutateElement` does, the size they span.
    pub fn set_points(&mut self, points: &[Point]) {
        let [width, height] = size_of(points);
        self.set_num("width", width);
        self.set_num("height", height);
        self.set(
            "points",
            Value::Array(points.iter().map(|&point| point_value(point)).collect()),
        );
    }

    pub fn text(&self) -> &str {
        self.str("text").unwrap_or_default()
    }

    pub fn original_text(&self) -> &str {
        self.str("originalText").unwrap_or_else(|| self.text())
    }

    pub fn font(&self) -> Font {
        let truthy = |key: &str, default: f64| {
            self.num(key)
                .filter(|value| *value != 0.0)
                .unwrap_or(default)
        };
        Font {
            family: truthy("fontFamily", DEFAULT_FONT_FAMILY),
            size: truthy("fontSize", DEFAULT_FONT_SIZE),
        }
    }

    pub fn line_height(&self) -> f64 {
        self.num("lineHeight")
            .filter(|height| *height != 0.0)
            .unwrap_or_else(|| line_height(self.font().family))
    }

    pub fn text_align(&self) -> &str {
        self.str("textAlign").unwrap_or(LEFT)
    }

    pub fn vertical_align(&self) -> &str {
        self.str("verticalAlign").unwrap_or(TOP)
    }

    pub fn auto_resize(&self) -> bool {
        self.flag("autoResize").unwrap_or(true)
    }

    pub fn label_position(&self) -> Option<f64> {
        self.num("labelPosition")
    }

    fn roundness(&self) -> Option<Roundness> {
        let roundness = self.get("roundness")?.as_object()?;
        Some(match roundness.get("type").and_then(Value::as_u64) {
            Some(1 | 2) => Roundness::Proportional,
            Some(3) => Roundness::Adaptive(roundness.get("value").and_then(Value::as_f64)),
            _ => Roundness::Other,
        })
    }

    /// The element's box as its outline form, which every element but lines and arrows has.
    pub fn shape(&self) -> Outline {
        let form = match self.kind() {
            ELLIPSE => Form::Ellipse,
            DIAMOND => Form::Diamond,
            _ => Form::Rectanguloid,
        };
        let (width, height) = (self.width(), self.height());
        let roundness = self.roundness();
        let radius = match (self.kind(), roundness) {
            (STICKY_NOTE, None) => 0.0,
            (STICKY_NOTE, Some(_)) => {
                (width.min(height) * STICKY_NOTE_CORNER_RATIO).min(STICKY_NOTE_MAX_CORNER_RADIUS)
            }
            _ => corner_radius(width.min(height), roundness),
        };
        Outline {
            form,
            x: self.x(),
            y: self.y(),
            width,
            height,
            angle: self.angle(),
            stroke_width: self.stroke_width(),
            roundness,
            radius,
            frame: matches!(self.kind(), FRAME | MAGIC_FRAME),
        }
    }

    /// The axis-aligned box around the element as drawn, a line's or arrow's from its path.
    pub fn bounds(&self) -> Bounds {
        match self.is_linear() {
            true => linear::path_bounds(self),
            false => self.shape().bounds(),
        }
    }

    /// `isBindableElement`: the outline of an element arrows can bind to.
    pub fn outline(&self) -> Option<Outline> {
        let bindable = match self.kind() {
            RECTANGLE | STICKY_NOTE | DIAMOND | ELLIPSE | FRAME | MAGIC_FRAME => true,
            "image" | "iframe" | "embeddable" => true,
            TEXT => self.container_id().is_none(),
            _ => false,
        };
        (bindable && !self.is_deleted()).then(|| self.shape())
    }
}

/// The elements of a scene in their order, found by id the way the editor's non-deleted elements
/// map finds them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Elements {
    list: Vec<Element>,
    positions: HashMap<String, usize>,
}

impl Elements {
    pub fn new(list: Vec<Element>) -> Self {
        let mut elements = Self {
            list,
            positions: HashMap::new(),
        };
        elements.reindex();
        elements
    }

    fn reindex(&mut self) {
        self.positions = self
            .list
            .iter()
            .enumerate()
            .map(|(position, element)| (element.id().to_owned(), position))
            .collect();
    }

    pub fn list(&self) -> &[Element] {
        &self.list
    }

    pub fn list_mut(&mut self) -> &mut [Element] {
        &mut self.list
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.get(id).is_some()
    }

    pub fn get(&self, id: &str) -> Option<&Element> {
        self.positions
            .get(id)
            .map(|&position| &self.list[position])
            .filter(|element| !element.is_deleted())
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Element> {
        let position = *self.positions.get(id)?;
        Some(&mut self.list[position]).filter(|element| !element.is_deleted())
    }

    /// Adds the element at the end, or in place of the one with its id, as `Map.set` does.
    pub fn put(&mut self, element: Element) {
        match self.positions.get(element.id()) {
            Some(&position) => self.list[position] = element,
            None => {
                self.positions
                    .insert(element.id().to_owned(), self.list.len());
                self.list.push(element);
            }
        }
    }

    /// Adds the element right after the one with `anchor`'s id, or at the end without it.
    pub fn insert_after(&mut self, anchor: &str, element: Element) {
        let position = self
            .positions
            .get(anchor)
            .map_or(self.list.len(), |&position| position + 1);
        self.list.insert(position, element);
        self.reindex();
    }

    pub fn retain(&mut self, keep: impl FnMut(&Element) -> bool) {
        self.list.retain(keep);
        self.reindex();
    }

    /// Moves each frame right after the last of its children, where Excalidraw keeps a frame, and
    /// clears the `index` of each frame it moves, so that frame takes a key in its new place. A
    /// label may follow the frame, as the pinned editor's skeletons place an arrow's label.
    pub fn frames_after_children(&mut self) {
        let frames: Vec<String> = self
            .list
            .iter()
            .filter(|element| matches!(element.kind(), FRAME | MAGIC_FRAME))
            .map(|frame| frame.id().to_owned())
            .collect();
        for frame_id in frames {
            let Some(&at) = self.positions.get(&frame_id) else {
                continue;
            };
            let last_child = self.list.iter().rposition(|element| {
                element.str(FRAME_ID) == Some(frame_id.as_str()) && element.container_id().is_none()
            });
            let Some(last_child) = last_child.filter(|&last_child| last_child > at) else {
                continue;
            };
            let mut frame = self.list.remove(at);
            frame.set(INDEX, Value::Null);
            self.list.insert(last_child, frame);
            self.reindex();
        }
    }
}

/// `_newElementBase`: a new element of `kind` with the base fields `opts` gives, defaulted as the
/// editor defaults them.
pub fn new_element(kind: &str, opts: &Map<String, Value>) -> Element {
    let now = Value::from(now_millis());
    let given = |key: &str, default: Value| opts.get(key).cloned().unwrap_or(default);
    let id = opts
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map_or_else(random_id, str::to_owned);
    let mut map = Map::new();
    let mut insert = |key: &str, value: Value| {
        map.insert(key.to_owned(), value);
    };
    insert("id", Value::String(id));
    insert("type", Value::String(kind.to_owned()));
    insert("x", given("x", number(0.0)));
    insert("y", given("y", number(0.0)));
    insert("width", given("width", number(0.0)));
    insert("height", given("height", number(0.0)));
    insert("angle", given("angle", number(0.0)));
    insert(
        "strokeColor",
        given("strokeColor", DEFAULT_STROKE_COLOR.into()),
    );
    insert(
        "backgroundColor",
        given("backgroundColor", DEFAULT_BACKGROUND_COLOR.into()),
    );
    insert("fillStyle", given("fillStyle", DEFAULT_FILL_STYLE.into()));
    insert(
        "strokeWidth",
        given("strokeWidth", number(DEFAULT_STROKE_WIDTH)),
    );
    insert(
        "strokeStyle",
        given("strokeStyle", DEFAULT_STROKE_STYLE.into()),
    );
    insert("roughness", given("roughness", number(DEFAULT_ROUGHNESS)));
    insert("opacity", given("opacity", number(DEFAULT_OPACITY)));
    insert("groupIds", given("groupIds", json!([])));
    insert("frameId", given("frameId", Value::Null));
    insert("index", Value::Null);
    insert("roundness", given("roundness", Value::Null));
    insert("seed", Value::from(random_integer()));
    insert("version", Value::from(1));
    insert("versionNonce", Value::from(random_integer()));
    insert("isDeleted", Value::Bool(false));
    insert("boundElements", given("boundElements", Value::Null));
    insert("updated", now.clone());
    insert("created", now);
    insert("link", given("link", Value::Null));
    insert("locked", given("locked", Value::Bool(false)));
    if let Some(custom) = opts.get("customData") {
        insert("customData", custom.clone());
    }
    Element(map)
}

/// A number as `JSON.stringify` writes it: whole numbers without a fraction.
pub fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER {
        return Value::from(value as i64);
    }
    Number::from_f64(value).map_or(Value::Null, Value::Number)
}

fn point_value([x, y]: Point) -> Value {
    Value::Array(vec![number(x), number(y)])
}

pub fn point_of(value: &Value) -> Option<Point> {
    match value.as_array()?.as_slice() {
        [x, y] => Some([x.as_f64()?, y.as_f64()?]),
        _ => None,
    }
}

/// `getSizeFromPoints`.
pub fn size_of(points: &[Point]) -> [f64; 2] {
    let span = |axis: usize| {
        let values = points.iter().map(|point| point[axis]);
        values.clone().fold(f64::NEG_INFINITY, f64::max) - values.fold(f64::INFINITY, f64::min)
    };
    [span(0), span(1)]
}

/// `randomId`: a nanoid.
pub fn random_id() -> String {
    (0..ID_LENGTH)
        .map(|_| char::from(ID_ALPHABET[fastrand::usize(..ID_ALPHABET.len())]))
        .collect()
}

/// `randomInteger`.
pub fn random_integer() -> u32 {
    fastrand::u32(..RANDOM_INTEGER_BOUND)
}

/// `getUpdatedTimestamp`: milliseconds since the epoch.
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(10.0 => "10"; "whole")]
    #[test_case(-0.0 => "0"; "negative_zero")]
    #[test_case(40.007999999999996 => "40.007999999999996"; "fraction")]
    fn numbers_print_as_javascript_prints_them(value: f64) -> String {
        number(value).to_string()
    }

    #[test]
    fn putting_an_existing_id_keeps_its_place() {
        let element = |id: &str, x: f64| {
            Element::from_map(json!({ "id": id, "x": x }).as_object().cloned().unwrap())
        };
        let mut elements = Elements::new(vec![element("a", 0.0), element("b", 0.0)]);
        elements.put(element("a", 5.0));
        let ids: Vec<_> = elements.list().iter().map(Element::id).collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(elements.get("a").map(Element::x), Some(5.0));
    }
}
