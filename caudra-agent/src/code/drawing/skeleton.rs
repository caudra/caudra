//! Element skeletons expanded into elements, ported from `convertToExcalidrawElements` at the
//! pinned version: defaults, labels bound to their containers, arrows bound to the shapes their
//! `start` and `end` name or create and placed on them, and frames sized around their children.
//! An arrow may also bind to an element already in the drawing, which stays where it is.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::describe::quoted;
use super::element::{
    ARROW, DIAMOND, ELLIPSE, Element, Elements, End, FRAME, LINE, MAGIC_FRAME, ORBIT, RECTANGLE,
    STICKY_NOTE, TEXT, new_element, number, point_of,
};
use super::geometry::{PRECISION, Point, bounds_union, clamp, normalize, vector_from};
use super::measure::Metrics;
use super::text::{self, Placement};
use super::{DrawingError, MAX_TEXT_BYTES, binding, linear};

const DEFAULT_DIMENSION: f64 = 100.0;
const DEFAULT_LINEAR_WIDTH: f64 = 100.0;
const DEFAULT_LINEAR_HEIGHT: f64 = 0.0;
const DEFAULT_END_ARROWHEAD: &str = "arrow";
const FRAME_PADDING: f64 = 10.0;
const CENTER_POSITION: f64 = 0.5;
const MIN_POINTS: usize = 2;
const CREATABLE: [&str; 8] = [
    RECTANGLE,
    ELLIPSE,
    DIAMOND,
    TEXT,
    ARROW,
    LINE,
    FRAME,
    MAGIC_FRAME,
];
const NOT_YET: [&str; 5] = [STICKY_NOTE, "image", "freedraw", "iframe", "embeddable"];
/// The elements that take a label.
pub const CONTAINERS: [&str; 4] = [RECTANGLE, ELLIPSE, DIAMOND, ARROW];
const END_SHAPES: [&str; 4] = [RECTANGLE, ELLIPSE, DIAMOND, TEXT];
const NUMBER_KEYS: [&str; 12] = [
    "x",
    "y",
    "width",
    "height",
    "angle",
    "strokeWidth",
    "roughness",
    "opacity",
    "fontSize",
    "fontFamily",
    "lineHeight",
    "labelPosition",
];
const ELBOW_ARROWS: &str = "elbow arrows cannot be added yet; add a straight or curved arrow";
const ELEMENT_ID: &str = "elementId";

/// An arrow end a call bound that was left unbound, because the arrow's line misses the element
/// or stops short of it. It reads as `the end of "ab" to "b"`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Unbound {
    pub arrow: String,
    pub end: End,
    pub element: String,
}

impl fmt::Display for Unbound {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "the {} of {} to {}",
            end_key(self.end),
            quoted(&self.arrow),
            quoted(&self.element)
        )
    }
}

/// A skeleton and its path in the call's elements, such as `elements[2]`, or
/// `elements[2].elements[0]` for one a slide holds.
#[derive(Clone, Debug)]
pub struct Placed<'s> {
    pub path: String,
    pub skeleton: Cow<'s, Map<String, Value>>,
}

impl<'s> Placed<'s> {
    pub fn new(path: String, skeleton: Cow<'s, Map<String, Value>>) -> Self {
        Self { path, skeleton }
    }

    /// The error for `problem` with this skeleton.
    pub fn refused(&self, problem: impl fmt::Display) -> DrawingError {
        DrawingError::Skeleton(format!("{}: {problem}", self.path))
    }
}

/// The skeleton with excalidraw-mcp's `startBinding` and `endBinding`, `{ elementId, fixedPoint }`,
/// read as the `start` and `end` `{ id }` they stand for. Every other field of theirs goes into
/// `ignored`, named by its path in the call's elements: a bound end meets its shape where the
/// arrow points, as with `start` and `end`.
pub fn unaliased<'s>(
    placed: Placed<'s>,
    ignored: &mut Vec<String>,
) -> Result<Placed<'s>, DrawingError> {
    let skeleton = placed.skeleton.as_ref();
    let kind = kind_of(skeleton);
    let aliased: Vec<End> = End::BOTH
        .into_iter()
        .filter(|end| {
            skeleton
                .get(end.binding_key())
                .is_some_and(|binding| !binding.is_null())
        })
        .collect();
    if aliased.is_empty() || !CREATABLE.contains(&kind) {
        return Ok(placed);
    }
    let at = |problem: String| placed.refused(problem);
    let mut unaliased = skeleton.clone();
    for end in aliased {
        let (alias, key) = (end.binding_key(), end_key(end));
        if kind != ARROW {
            return Err(at(format!("a {kind} takes no {alias}")));
        }
        if skeleton.get(key).is_some_and(|given| !given.is_null()) {
            return Err(at(format!("give {key} or {alias}, not both")));
        }
        let binding = unaliased.remove(alias).unwrap_or_default();
        let binding = binding
            .as_object()
            .ok_or_else(|| at(format!("{alias} must be an object")))?;
        let id = binding
            .get(ELEMENT_ID)
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| at(format!("{alias} needs the {ELEMENT_ID} it binds to")))?;
        ignored.extend(
            binding
                .keys()
                .filter(|field| *field != ELEMENT_ID)
                .map(|field| format!("{}.{alias}.{field}", placed.path)),
        );
        unaliased.insert(key.to_owned(), json!({ "id": id }));
    }
    Ok(Placed::new(placed.path.clone(), Cow::Owned(unaliased)))
}

/// Adds the elements the `placed` skeletons describe after those in `elements`, and returns the
/// arrow ends it left unbound.
pub fn expand(
    elements: &mut Elements,
    metrics: &Metrics,
    placed: &[Placed<'_>],
) -> Result<Vec<Unbound>, DrawingError> {
    validate(elements, placed)?;
    let skeletons: Vec<&Map<String, Value>> = placed
        .iter()
        .map(|placed| placed.skeleton.as_ref())
        .collect();
    let scene_ids: HashSet<String> = elements
        .list()
        .iter()
        .map(|element| element.id().to_owned())
        .collect();
    let mut created = Vec::with_capacity(skeletons.len());
    for skeleton in skeletons {
        let element = new_from(metrics, skeleton);
        created.push((element.id().to_owned(), skeleton));
        elements.put(element);
    }
    let mut label_points = HashMap::new();
    let mut unmeasured = Vec::new();
    for (id, skeleton) in &created {
        if let Some(label) = label_of(skeleton) {
            let mut props = label.clone();
            props.remove("id");
            let label_id = text::add_label(elements, metrics, id, &props, Placement::End)?;
            if kind_of(skeleton) == ARROW {
                let point = elements
                    .get(&label_id)
                    .and_then(Element::label_position)
                    .zip(elements.get(id))
                    .and_then(|(position, arrow)| linear::point_at(arrow, position));
                if let Some(point) = point {
                    label_points.insert(label_id.clone(), point);
                }
                unmeasured.push(label_id);
            }
        }
        if kind_of(skeleton) == ARROW {
            bind_ends(elements, metrics, &scene_ids, id, skeleton)?;
        }
    }
    let arrows: Vec<&str> = created
        .iter()
        .filter(|(_, skeleton)| kind_of(skeleton) == ARROW)
        .map(|(id, _)| id.as_str())
        .collect();
    let unbound = place_arrows(elements, metrics, &arrows, &label_points, &mut unmeasured)?;
    for label_id in unmeasured {
        text::redraw(elements, metrics, &label_id)?;
    }
    let frames: Vec<&(String, &Map<String, Value>)> = created
        .iter()
        .filter(|(_, skeleton)| matches!(kind_of(skeleton), FRAME | MAGIC_FRAME))
        .collect();
    let held: HashSet<&str> = frames
        .iter()
        .flat_map(|&&(_, skeleton)| children_of(skeleton))
        .collect();
    for (id, skeleton) in frames {
        size_frame(elements, id, skeleton, &unbound, &held)?;
    }
    Ok(unbound)
}

pub fn kind_of(skeleton: &Map<String, Value>) -> &str {
    skeleton
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// The skeleton's `label`, when its text is not empty.
fn label_of(skeleton: &Map<String, Value>) -> Option<&Map<String, Value>> {
    skeleton
        .get("label")
        .and_then(Value::as_object)
        .filter(|label| {
            label
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty())
        })
}

/// JavaScript's `value || fallback` for a number field.
fn truthy(map: &Map<String, Value>, key: &str) -> Option<f64> {
    map.get(key)
        .and_then(Value::as_f64)
        .filter(|value| *value != 0.0 && !value.is_nan())
}

/// JavaScript's `value ?? fallback` for a number field.
fn given_or(map: &Map<String, Value>, key: &str, fallback: f64) -> f64 {
    map.get(key).and_then(Value::as_f64).unwrap_or(fallback)
}

fn validate(elements: &Elements, placed: &[Placed<'_>]) -> Result<(), DrawingError> {
    let mut ids = HashSet::new();
    for placed in placed {
        let skeleton = placed.skeleton.as_ref();
        let at = |problem: &str| placed.refused(problem);
        let kind = kind_of(skeleton);
        if NOT_YET.contains(&kind) {
            return Err(DrawingError::Unsupported(format!(
                "{kind} elements cannot be added yet"
            )));
        }
        if !CREATABLE.contains(&kind) {
            return Err(at(&format!(
                "unknown type {kind:?}; use one of {}",
                CREATABLE.join(", ")
            )));
        }
        if skeleton.get("elbowed").and_then(Value::as_bool) == Some(true) {
            return Err(DrawingError::Unsupported(ELBOW_ARROWS.to_owned()));
        }
        if let Some(id) = skeleton.get("id").filter(|id| !id.is_null()) {
            let id = id
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| at("id must be a non-empty string"))?;
            if elements.contains(id) || !ids.insert(id) {
                return Err(DrawingError::DuplicateId(id.to_owned()));
            }
        }
        numbers(skeleton).map_err(|problem| at(&problem))?;
        if let Some(points) = skeleton.get("points") {
            points_of(points).map_err(|problem| at(&problem))?;
        }
        bounded_text(skeleton.get("text"))?;
        for key in ["label", "start", "end"] {
            let Some(part) = skeleton.get(key).filter(|part| !part.is_null()) else {
                continue;
            };
            let part = part
                .as_object()
                .ok_or_else(|| at(&format!("{key} must be an object")))?;
            let allowed = match key {
                "label" => CONTAINERS.contains(&kind),
                _ => kind == ARROW,
            };
            if !allowed {
                return Err(at(&format!("a {kind} takes no {key}")));
            }
            numbers(part).map_err(|problem| at(&format!("{key}: {problem}")))?;
            bounded_text(part.get("text"))?;
        }
        if matches!(kind, FRAME | MAGIC_FRAME) {
            let children = skeleton
                .get("children")
                .and_then(Value::as_array)
                .filter(|children| children.iter().all(Value::is_string))
                .ok_or_else(|| at("a frame needs children: the ids of the elements it holds"))?;
            if children.is_empty()
                && (["x", "y"]
                    .iter()
                    .any(|key| skeleton.get(*key).and_then(Value::as_f64).is_none())
                    || !sized(skeleton))
            {
                return Err(at(
                    "a frame without children needs its x, y, width and height",
                ));
            }
        }
    }
    Ok(())
}

pub fn numbers(map: &Map<String, Value>) -> Result<(), String> {
    for key in NUMBER_KEYS {
        if let Some(value) = map.get(key).filter(|value| !value.is_null())
            && !value.as_f64().is_some_and(f64::is_finite)
        {
            return Err(format!("{key} must be a number"));
        }
    }
    Ok(())
}

/// Points as `[[x, y], …]`, at least two of them.
pub fn points_of(value: &Value) -> Result<Vec<Point>, String> {
    let points: Option<Vec<Point>> = value.as_array().and_then(|points| {
        points
            .iter()
            .map(|point| point_of(point).filter(|point| point.iter().all(|axis| axis.is_finite())))
            .collect()
    });
    points
        .filter(|points| points.len() >= MIN_POINTS)
        .ok_or_else(|| format!("points must be at least {MIN_POINTS} [x, y] pairs of numbers"))
}

pub fn bounded_text(text: Option<&Value>) -> Result<(), DrawingError> {
    match text.and_then(Value::as_str).map(str::len) {
        Some(size) if size > MAX_TEXT_BYTES => Err(DrawingError::TextTooLong { size }),
        _ => Ok(()),
    }
}

/// The element of the first pass, before labels and bindings.
fn new_from(metrics: &Metrics, skeleton: &Map<String, Value>) -> Element {
    let kind = kind_of(skeleton);
    match kind {
        RECTANGLE | ELLIPSE | DIAMOND => {
            let sized_by_label = label_of(skeleton).is_some();
            let dimension = |key: &str| match (sized_by_label, skeleton.get(key)) {
                (true, None) => 0.0,
                _ => truthy(skeleton, key).unwrap_or(DEFAULT_DIMENSION),
            };
            let mut opts = skeleton.clone();
            opts.insert("width".to_owned(), number(dimension("width")));
            opts.insert("height".to_owned(), number(dimension("height")));
            new_element(kind, &opts)
        }
        LINE | ARROW => {
            let width = truthy(skeleton, "width").unwrap_or(DEFAULT_LINEAR_WIDTH);
            let height = truthy(skeleton, "height").unwrap_or(DEFAULT_LINEAR_HEIGHT);
            let mut opts = Map::new();
            opts.insert("width".to_owned(), number(width));
            opts.insert("height".to_owned(), number(height));
            if kind == ARROW {
                opts.insert(
                    "endArrowhead".to_owned(),
                    Value::from(DEFAULT_END_ARROWHEAD),
                );
            }
            opts.insert(
                "points".to_owned(),
                json!([[0, 0], [number(width), number(height)]]),
            );
            opts.extend(skeleton.clone());
            linear_element(kind, &opts)
        }
        TEXT => text::new_text(metrics, skeleton),
        _ => {
            let mut opts = Map::new();
            opts.insert("x".to_owned(), number(0.0));
            opts.insert("y".to_owned(), number(0.0));
            opts.extend(skeleton.clone());
            let mut frame = new_element(kind, &opts);
            let name = skeleton
                .get("name")
                .filter(|name| name.as_str().is_some_and(|name| !name.is_empty()))
                .cloned();
            frame.set("name", name.unwrap_or(Value::Null));
            frame
        }
    }
}

/// `newLinearElement` and `newArrowElement`; an arrow's size then comes from its points.
fn linear_element(kind: &str, opts: &Map<String, Value>) -> Element {
    let named = |key: &str| {
        opts.get(key)
            .filter(|value| value.as_str().is_some_and(|value| !value.is_empty()))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let mut element = new_element(kind, opts);
    element.set(
        "points",
        opts.get("points")
            .filter(|points| !points.is_null())
            .cloned()
            .unwrap_or(json!([])),
    );
    element.set("startBinding", Value::Null);
    element.set("endBinding", Value::Null);
    match kind == ARROW {
        true => {
            element.set("startArrowhead", named("startArrowhead"));
            element.set("endArrowhead", named("endArrowhead"));
            element.set("elbowed", Value::Bool(false));
            let points = element.points();
            element.set_points(&points);
        }
        false => {
            element.set("startArrowhead", Value::Null);
            element.set("endArrowhead", Value::Null);
            element.set(
                "polygon",
                opts.get("polygon")
                    .filter(|polygon| !polygon.is_null())
                    .cloned()
                    .unwrap_or(Value::Bool(false)),
            );
        }
    }
    element
}

fn end_key(end: End) -> &'static str {
    match end {
        End::Start => "start",
        End::End => "end",
    }
}

/// `bindLinearElementToElement`: binds each end the skeleton gives to the element it names, or to
/// a shape or text it creates there.
fn bind_ends(
    elements: &mut Elements,
    metrics: &Metrics,
    scene_ids: &HashSet<String>,
    arrow_id: &str,
    skeleton: &Map<String, Value>,
) -> Result<(), DrawingError> {
    for end in End::BOTH {
        let Some(given) = skeleton.get(end_key(end)).and_then(Value::as_object) else {
            continue;
        };
        let Some(arrow) = elements.get(arrow_id).cloned() else {
            return Ok(());
        };
        if let Some(bound_id) = end_element(elements, metrics, scene_ids, &arrow, end, given)? {
            binding::bind(elements, arrow_id, &bound_id, ORBIT, end);
        }
    }
    Ok(())
}

/// The element an arrow's end binds to: one already in the drawing as it is, one from this call
/// remade with the end's fields over its own, or a new one placed so the arrow points into it.
fn end_element(
    elements: &mut Elements,
    metrics: &Metrics,
    scene_ids: &HashSet<String>,
    arrow: &Element,
    end: End,
    given: &Map<String, Value>,
) -> Result<Option<String>, DrawingError> {
    let named = given
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let existing = named.and_then(|id| elements.get(id)).cloned();
    let kind = match (&existing, given.get("type").and_then(Value::as_str), named) {
        (Some(element), _, _) => element.kind().to_owned(),
        (None, Some(kind), _) => kind.to_owned(),
        (None, None, Some(id)) => return Err(DrawingError::UnknownId(id.to_owned())),
        (None, None, None) => return Ok(None),
    };
    let unbindable = || {
        DrawingError::Skeleton(format!(
            "an arrow's {} can bind only to a rectangle, ellipse, diamond, text or frame, not a {kind}",
            end_key(end)
        ))
    };
    if let Some(element) = &existing {
        if element.outline().is_none() {
            return Err(unbindable());
        }
        if scene_ids.contains(element.id()) {
            return Ok(Some(element.id().to_owned()));
        }
    }
    if !END_SHAPES.contains(&kind.as_str()) {
        return Err(unbindable());
    }
    let width = given_or(given, "width", DEFAULT_DIMENSION);
    let height = given_or(given, "height", DEFAULT_DIMENSION);
    let [x, y] = end_shape_position(arrow, end, &kind, width, height);
    let mut opts = Map::new();
    opts.insert("x".to_owned(), number(truthy(given, "x").unwrap_or(x)));
    opts.insert("y".to_owned(), number(truthy(given, "y").unwrap_or(y)));
    opts.insert("width".to_owned(), number(width));
    opts.insert("height".to_owned(), number(height));
    if let Some(element) = &existing {
        opts.extend(element.as_map().clone());
    }
    opts.extend(given.clone());
    let element = match kind.as_str() {
        TEXT => {
            let text = match &existing {
                Some(element) => element.text().to_owned(),
                None => given
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            };
            opts.insert("text".to_owned(), Value::String(text));
            let mut element = text::new_text(metrics, &opts);
            let [x, y] = end_shape_position(arrow, end, TEXT, element.width(), element.height());
            let kept_x = (end == End::End && existing.is_some()).then(|| element.x());
            element.set_num("x", truthy(given, "x").or(kept_x).unwrap_or(x));
            element.set_num("y", truthy(given, "y").unwrap_or(y));
            element
        }
        _ => new_element(&kind, &opts),
    };
    let id = element.id().to_owned();
    elements.put(element);
    Ok(Some(id))
}

/// `getArrowEndShapePosition`: where a shape this big goes for the arrow's end to sit on its
/// outline, centered on the end segment extended past the end, so the arrow points into it.
fn end_shape_position(arrow: &Element, end: End, kind: &str, width: f64, height: f64) -> Point {
    let points = arrow.points();
    let (tip, next) = match end {
        End::Start => (points.first().copied(), points.get(1).copied()),
        End::End => (
            points.last().copied(),
            points
                .len()
                .checked_sub(2)
                .and_then(|index| points.get(index))
                .copied(),
        ),
    };
    let tip = tip.unwrap_or_default();
    let [mut dx, mut dy] = next.map_or([0.0, 0.0], |next| vector_from(tip, next));
    let length = dx.hypot(dy);
    if length != 0.0 && !length.is_nan() {
        dx /= length;
        dy /= length;
    } else {
        dx = match end {
            End::Start => -1.0,
            End::End => 1.0,
        };
    }
    let (a, b) = (width / 2.0, height / 2.0);
    let distance = match kind {
        ELLIPSE | DIAMOND => {
            let denominator = match kind {
                ELLIPSE => (b * dx).hypot(a * dy),
                _ => b * dx.abs() + a * dy.abs(),
            };
            match denominator != 0.0 && !denominator.is_nan() {
                true => a * b / denominator,
                false => 0.0,
            }
        }
        _ => {
            let along = |half: f64, direction: f64| match direction != 0.0 {
                true => half / direction.abs(),
                false => f64::INFINITY,
            };
            along(a, dx).min(along(b, dy))
        }
    };
    [
        arrow.x() + tip[0] + dx * distance - a,
        arrow.y() + tip[1] + dy * distance - b,
    ]
}

/// Places the new arrows that are bound on what they are bound to, the way the editor would on
/// its next change to them, and measures their labels along them. Returns the ends it unbound
/// because they were beyond the reach of what they were bound to.
fn place_arrows(
    elements: &mut Elements,
    metrics: &Metrics,
    arrows: &[&str],
    label_points: &HashMap<String, Point>,
    unmeasured: &mut Vec<String>,
) -> Result<Vec<Unbound>, DrawingError> {
    let mut unbound = Vec::new();
    for &arrow_id in arrows {
        let Some(arrow) = elements.get(arrow_id).cloned() else {
            continue;
        };
        let last = arrow.points().len().saturating_sub(1);
        let mut extended = Vec::new();
        for end in End::BOTH {
            if !binding::beyond_binding_area(elements, &arrow, end) {
                continue;
            }
            if let Some(point) = binding::end_extension(elements, &arrow, end) {
                let index = match end {
                    End::Start => 0,
                    End::End => last,
                };
                extended.push((index, linear::local_point(&arrow, point)));
            } else if let Some(element) = binding::unbind(elements, arrow_id, end) {
                unbound.push(Unbound {
                    arrow: arrow_id.to_owned(),
                    end,
                    element,
                });
            }
        }
        if !extended.is_empty()
            && let Some(arrow) = elements.get_mut(arrow_id)
        {
            linear::move_points(arrow, &extended, false);
        }
        for end in End::BOTH {
            let Some(bound) = elements.get(arrow_id).and_then(|arrow| arrow.binding(end)) else {
                continue;
            };
            if elements
                .get(&bound.element_id)
                .is_some_and(|element| element.outline().is_some())
            {
                binding::bind(elements, arrow_id, &bound.element_id, &bound.mode, end);
            }
        }
        let bound = elements.get(arrow_id).is_some_and(|arrow| {
            End::BOTH.into_iter().any(|end| {
                arrow
                    .binding(end)
                    .is_some_and(|binding| elements.contains(&binding.element_id))
            })
        });
        if !bound {
            continue;
        }
        binding::update_bound_arrow(elements, metrics, arrow_id, false)?;
        let Some(label_id) = elements
            .get(arrow_id)
            .and_then(Element::bound_text_id)
            .filter(|id| elements.contains(id))
        else {
            continue;
        };
        unmeasured.retain(|id| *id != label_id);
        let (Some(arrow), Some(mut label)) = (
            elements.get(arrow_id).cloned(),
            elements.get(&label_id).cloned(),
        ) else {
            continue;
        };
        if let Some(position) = label_points
            .get(&label_id)
            .and_then(|&point| linear::parameter_at(&arrow, point))
        {
            label.set_num("labelPosition", clamp_off_ends(&arrow, &label, position));
        }
        let [x, y] = linear::label_position(&arrow, &label);
        label.set_num("x", x);
        label.set_num("y", y);
        elements.put(label);
    }
    Ok(unbound)
}

/// `clampLabelPositionOffEnds`: a label at an end of its arrow, moved along it until it clears
/// the end and its arrowhead.
fn clamp_off_ends(arrow: &Element, label: &Element, position: f64) -> f64 {
    if position > PRECISION && position < 1.0 - PRECISION {
        return position;
    }
    let points = arrow.points();
    let (Some(&first), Some(&second)) = (points.first(), points.get(1)) else {
        return position;
    };
    let last = points.len() - 1;
    let length = linear::path_length(arrow);
    let margin = |from: Point, to: Point, end: End| {
        let [dx, dy] = normalize(vector_from(to, from));
        let head = arrow
            .arrowhead(end)
            .filter(|head| !head.is_empty())
            .map_or(0.0, linear::arrowhead_size);
        (dx.abs() * label.width() + dy.abs() * label.height()) / 2.0 + head
    };
    let min = margin(first, second, End::Start) / length;
    let max = 1.0 - margin(points[last], points[last - 1], End::End) / length;
    match min < max {
        true => clamp(position, min, max),
        false => CENTER_POSITION,
    }
}

/// Whether a frame skeleton gives its width and height, which keeps the box it gives.
fn sized(skeleton: &Map<String, Value>) -> bool {
    truthy(skeleton, "width").is_some() && truthy(skeleton, "height").is_some()
}

fn children_of(skeleton: &Map<String, Value>) -> impl Iterator<Item = &str> {
    skeleton
        .get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

/// Puts the frame's children in it, with their labels and the arrows bound to them, and sizes it
/// around them unless the skeleton gave its box. A frame given its width and height keeps them and
/// the `x` and `y` it was given. An element some frame of the call names among its children, in
/// `held`, stays with that frame whatever it is bound to.
fn size_frame(
    elements: &mut Elements,
    frame_id: &str,
    skeleton: &Map<String, Value>,
    unbound: &[Unbound],
    held: &HashSet<&str>,
) -> Result<(), DrawingError> {
    let mut members = Vec::new();
    for child_id in children_of(skeleton) {
        let child = elements
            .get_mut(child_id)
            .ok_or_else(|| DrawingError::UnknownId(child_id.to_owned()))?;
        child.set("frameId", Value::from(frame_id));
        let mut attached: Vec<String> = child
            .bound_elements()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        attached.extend(
            unbound
                .iter()
                .filter(|end| end.element == child_id)
                .map(|end| end.arrow.clone()),
        );
        for id in attached {
            if held.contains(id.as_str()) {
                continue;
            }
            if let Some(element) = elements.get_mut(&id) {
                element.set("frameId", Value::from(frame_id));
                members.push(id);
            }
        }
        members.push(child_id.to_owned());
    }
    let [min_x, min_y, max_x, max_y] = members
        .iter()
        .filter_map(|id| elements.get(id))
        .map(Element::bounds)
        .reduce(bounds_union)
        .map_or(
            [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            |[min_x, min_y, max_x, max_y]| {
                [
                    min_x - FRAME_PADDING,
                    min_y - FRAME_PADDING,
                    max_x + FRAME_PADDING,
                    max_y + FRAME_PADDING,
                ]
            },
        );
    let Some(frame) = elements.get_mut(frame_id) else {
        return Ok(());
    };
    let coordinate = |key: &str| match sized(skeleton) {
        true => skeleton.get(key).and_then(Value::as_f64),
        false => truthy(skeleton, key),
    };
    let x = coordinate("x").unwrap_or(min_x);
    let y = coordinate("y").unwrap_or(min_y);
    let width = truthy(frame.as_map(), "width").unwrap_or(max_x - min_x);
    let height = truthy(frame.as_map(), "height").unwrap_or(max_y - min_y);
    frame.set_num("x", x);
    frame.set_num("y", y);
    frame.set_num("width", width);
    frame.set_num("height", height);
    Ok(())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn arrow(points: Value) -> Element {
        Element::from_map(
            json!({ "type": "arrow", "x": 100, "y": 100, "points": points })
                .as_object()
                .cloned()
                .unwrap_or_default(),
        )
    }

    #[test_case(End::Start, RECTANGLE => [0.0, 50.0]; "rectangle_before_the_start")]
    #[test_case(End::End, ELLIPSE => [300.0, 50.0]; "ellipse_past_the_end")]
    #[test_case(End::End, DIAMOND => [300.0, 50.0]; "diamond_past_the_end")]
    fn new_end_shapes_sit_where_the_arrow_points_into_them(end: End, kind: &str) -> Point {
        end_shape_position(&arrow(json!([[0, 0], [200, 0]])), end, kind, 100.0, 100.0)
    }

    #[test]
    fn a_pointless_end_segment_points_away_from_the_arrow() {
        let position = end_shape_position(
            &arrow(json!([[0, 0], [0, 0]])),
            End::Start,
            RECTANGLE,
            100.0,
            100.0,
        );
        assert_eq!(position, [0.0, 50.0]);
    }

    #[test_case(json!([[0, 0]]); "one_point")]
    #[test_case(json!([[0, 0], [1]]); "short_pair")]
    #[test_case(json!([[0, 0], ["1", 2]]); "text")]
    fn points_need_two_number_pairs(points: Value) {
        assert!(points_of(&points).is_err());
    }
}
