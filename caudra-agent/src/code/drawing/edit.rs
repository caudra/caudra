//! Changes to a drawing, each made whole or refused whole: creating one from element skeletons,
//! adding skeletons, updating one element the way the editor would, and deleting elements. Every
//! element a change touches gets the next version, a new nonce and the time, as the editor gives
//! them, so an editor holding the drawing open takes the change.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::binding::{self, ELBOW_ARROWS};
use super::element::{
    Element, Elements, End, FRAME, FRAME_ID, MAGIC_FRAME, STICKY_NOTE, TEXT, now_millis,
    random_integer,
};
use super::index::sync_invalid_indices;
use super::measure::{Metrics, metrics};
use super::scene::Scene;
use super::skeleton::{self, CONTAINERS, Placed, Unbound, bounded_text, numbers, points_of};
use super::slides::{SETTINGS, apply_settings};
use super::text::{self, LABEL_POSITION, Placement};
use super::{DrawingError, MAX_ELEMENTS, MAX_SKELETONS, deck, linear};

pub(super) const CAMERA_UPDATE: &str = "cameraUpdate";
pub(super) const DELETE: &str = "delete";
pub(super) const RESTORE_CHECKPOINT: &str = "restoreCheckpoint";
const NO_CHECKPOINTS: &str = "drawings keep no checkpoints; add, update or delete elements instead";
const NO_DELETE_IDS: &str =
    "a delete entry needs ids: a list, or one string of comma-separated ids";
const CAMERA_SIZE: &str = "a cameraUpdate needs a width and height above 0";
const ID_SEPARATOR: char = ',';
const LABEL: &str = "label";
const TEXT_FIELD: &str = "text";
const POINTS: &str = "points";
const CUSTOM_DATA: &str = "customData";
/// Fields the drawing keeps itself: identity, order, history and the links between elements.
const KEPT: [&str; 17] = [
    "id",
    "type",
    "index",
    "version",
    "versionNonce",
    "seed",
    "updated",
    "created",
    "isDeleted",
    "boundElements",
    "containerId",
    "startBinding",
    "endBinding",
    "elbowed",
    "fixedSegments",
    "startIsSpecial",
    "endIsSpecial",
];
const SKELETON_ONLY: [&str; 3] = ["start", "end", "children"];
const GEOMETRY: [&str; 6] = ["x", "y", "width", "height", "angle", POINTS];
const SIZE: [&str; 2] = ["width", "height"];
const TEXT_LAYOUT: [&str; 7] = [
    TEXT_FIELD,
    "fontSize",
    "fontFamily",
    "lineHeight",
    "textAlign",
    "verticalAlign",
    "autoResize",
];
const LABEL_FIELDS: [&str; 9] = [
    TEXT_FIELD,
    "fontSize",
    "fontFamily",
    "lineHeight",
    "textAlign",
    "verticalAlign",
    "strokeColor",
    "opacity",
    LABEL_POSITION,
];
const STICKY_NOTES: &str =
    "sticky notes cannot be resized or relabeled yet; change them in the editor";
const PLACED_LABEL: &str = "a label is placed by its container; update the container instead";
const NEW_LABEL_TEXT: &str = "a new label needs its text";

/// A `cameraUpdate` entry: the part of the drawing to show, which is never written to it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Camera {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Camera {
    fn of(entry: &Map<String, Value>) -> Result<Self, DrawingError> {
        let field = |key: &str| {
            entry
                .get(key)
                .and_then(Value::as_f64)
                .filter(|value| value.is_finite())
                .ok_or_else(|| {
                    DrawingError::Skeleton(format!("a cameraUpdate needs a number {key}"))
                })
        };
        let camera = Self {
            x: field("x")?,
            y: field("y")?,
            width: field("width")?,
            height: field("height")?,
        };
        match camera.width > 0.0 && camera.height > 0.0 {
            true => Ok(camera),
            false => Err(DrawingError::Skeleton(CAMERA_SIZE.to_owned())),
        }
    }
}

/// What a change did, by element id in drawing order.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Change {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub removed: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<Camera>,
    /// Fields of `startBinding` and `endBinding` the change did not use, such as
    /// `elements[2].startBinding.fixedPoint`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ignored: Vec<String>,
    /// Arrow ends the change was asked to bind and left unbound.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unbound: Vec<Unbound>,
}

impl Change {
    /// Whether the drawing holds what it held before.
    pub fn left_unchanged(&self) -> bool {
        self.added.is_empty() && self.updated.is_empty() && self.removed.is_empty()
    }
}

/// A new drawing of `elements`, as [`Scene::add`] takes them, with `app_state` over the editor's
/// defaults for a new file.
pub fn create(
    elements: &[Value],
    app_state: Option<&Map<String, Value>>,
) -> Result<(Scene, Change), DrawingError> {
    let mut scene = Scene::new(app_state)?;
    let change = scene.add(elements)?;
    Ok((scene, change))
}

impl Scene {
    /// Adds the elements `skeletons` describe, as `convertToExcalidrawElements` makes them; an
    /// arrow's `start` and `end` may also name elements already in the drawing, and
    /// excalidraw-mcp's `startBinding` and `endBinding` bind as they do. A `cameraUpdate` entry
    /// gives the view to show, and a `delete` entry's `ids` are deleted before anything is added.
    pub fn add(&mut self, skeletons: &[Value]) -> Result<Change, DrawingError> {
        self.writable()?;
        let count = skeletons
            .iter()
            .map(|skeleton| skeleton.as_object().map_or(1, deck::count))
            .sum();
        if count > MAX_SKELETONS {
            return Err(DrawingError::TooManySkeletons { count });
        }
        let metrics = metrics()?;
        let mut camera = None;
        let mut doomed = Vec::new();
        let mut adding = Vec::with_capacity(skeletons.len());
        for (index, skeleton) in skeletons.iter().enumerate() {
            let path = format!("elements[{index}]");
            let skeleton = skeleton
                .as_object()
                .ok_or_else(|| DrawingError::Skeleton(format!("{path} is not an object")))?;
            match skeleton.get("type").and_then(Value::as_str) {
                Some(CAMERA_UPDATE) => camera = Some(Camera::of(skeleton)?),
                Some(DELETE) => doomed.extend(listed_ids(skeleton)?),
                Some(RESTORE_CHECKPOINT) => {
                    return Err(DrawingError::Unsupported(NO_CHECKPOINTS.to_owned()));
                }
                _ => adding.push(Placed::new(path, Cow::Borrowed(skeleton))),
            }
        }
        let mut elements = self.elements.clone();
        remove(&mut elements, &doomed)?;
        let mut ignored = Vec::new();
        let adding = deck::unfold(&elements, adding)?
            .into_iter()
            .map(|placed| skeleton::unaliased(placed, &mut ignored))
            .collect::<Result<Vec<_>, _>>()?;
        let unbound = skeleton::expand(&mut elements, metrics, &adding)?;
        let change = self.commit(elements, camera)?;
        Ok(Change {
            ignored,
            unbound,
            ..change
        })
    }

    /// Changes the element's fields to `props` the way the editor does: a moved shape takes its
    /// label along, a resized one rewraps it, a text's `text` or a container's `label` (its text,
    /// an object of label fields, or null to remove it) is measured again, and arrows bound to the
    /// element follow it.
    pub fn update(&mut self, id: &str, props: &Map<String, Value>) -> Result<Change, DrawingError> {
        self.writable()?;
        let metrics = metrics()?;
        let mut elements = self.elements.clone();
        let target = elements
            .get(id)
            .cloned()
            .ok_or_else(|| DrawingError::UnknownId(id.to_owned()))?;
        check(&elements, &target, props)?;
        let label_id = target
            .bound_text_id()
            .filter(|label| elements.contains(label));
        if !target.is_arrow()
            && let Some(label) = label_id
                .as_deref()
                .and_then(|label| elements.get_mut(label))
        {
            let moved = |key: &str| {
                props
                    .get(key)
                    .and_then(Value::as_f64)
                    .map_or(0.0, |value| value - target.num(key).unwrap_or_default())
            };
            label.set_num("x", label.x() + moved("x"));
            label.set_num("y", label.y() + moved("y"));
        }
        if let Some(element) = elements.get_mut(id) {
            for (key, value) in props {
                match key.as_str() {
                    LABEL => {}
                    POINTS => element.set_points(&points_of(value).map_err(DrawingError::Props)?),
                    TEXT_FIELD => {
                        element.set(TEXT_FIELD, value.clone());
                        element.set("originalText", value.clone());
                    }
                    key if key == CUSTOM_DATA || SETTINGS.contains(&key) => {}
                    _ => element.set(key, value.clone()),
                }
            }
            apply_settings(element.as_map_mut(), props).map_err(DrawingError::Props)?;
        }
        if SIZE.iter().any(|key| props.contains_key(*key)) {
            text::fit_label(&mut elements, metrics, id)?;
        }
        if let Some(label) = props.get(LABEL) {
            relabel(&mut elements, metrics, id, label_id.as_deref(), label)?;
        }
        if target.kind() == TEXT && TEXT_LAYOUT.iter().any(|key| props.contains_key(*key)) {
            text::redraw(&mut elements, metrics, id)?;
        }
        binding::update_bound_elements(&mut elements, metrics, id)?;
        if target.is_arrow() && GEOMETRY.iter().any(|key| props.contains_key(*key)) {
            binding::update_bound_arrow(&mut elements, metrics, id, false)?;
        }
        place_arrow_labels(&mut elements);
        self.commit(elements, None)
    }

    /// Deletes the elements with these ids and their labels, and unbinds what was bound to them.
    /// The elements of a deleted frame stay, in no frame.
    pub fn delete(&mut self, ids: &[String]) -> Result<Change, DrawingError> {
        self.writable()?;
        let mut elements = self.elements.clone();
        remove(&mut elements, ids)?;
        self.commit(elements, None)
    }

    /// Takes `elements` as the drawing's, with valid order keys, bumping the version of every
    /// element that changed.
    fn commit(
        &mut self,
        mut elements: Elements,
        camera: Option<Camera>,
    ) -> Result<Change, DrawingError> {
        elements.frames_after_children();
        sync_invalid_indices(elements.list_mut())?;
        let count = elements.len();
        if count > MAX_ELEMENTS {
            return Err(DrawingError::TooManyElements { count });
        }
        let before: HashMap<&str, &Element> = self
            .elements
            .list()
            .iter()
            .map(|element| (element.id(), element))
            .collect();
        let now = now_millis();
        let mut change = Change {
            camera,
            ..Change::default()
        };
        for element in elements.list_mut() {
            match before.get(element.id()) {
                None => change.added.push(element.id().to_owned()),
                Some(&previous) if previous != element => {
                    element.set_num("version", previous.num("version").unwrap_or_default() + 1.0);
                    element.set("versionNonce", Value::from(random_integer()));
                    element.set("updated", Value::from(now));
                    change.updated.push(element.id().to_owned());
                }
                Some(_) => {}
            }
        }
        let kept: HashSet<&str> = elements.list().iter().map(Element::id).collect();
        change.removed = self
            .elements
            .list()
            .iter()
            .map(Element::id)
            .filter(|id| !kept.contains(id))
            .map(str::to_owned)
            .collect();
        self.elements = elements;
        Ok(change)
    }
}

/// The ids a `delete` entry names in `ids` (or `id`): a list, or one comma-separated string.
fn listed_ids(entry: &Map<String, Value>) -> Result<Vec<String>, DrawingError> {
    let ids: Vec<String> = match entry.get("ids").or_else(|| entry.get("id")) {
        Some(Value::String(ids)) => ids
            .split(ID_SEPARATOR)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(Value::Array(ids)) => ids
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    match ids.is_empty() {
        true => Err(DrawingError::Skeleton(NO_DELETE_IDS.to_owned())),
        false => Ok(ids),
    }
}

fn check(
    elements: &Elements,
    target: &Element,
    props: &Map<String, Value>,
) -> Result<(), DrawingError> {
    let refuse = |problem: &str| Err(DrawingError::Props(problem.to_owned()));
    if target.is_elbow() {
        return Err(DrawingError::Unsupported(ELBOW_ARROWS.to_owned()));
    }
    for key in props.keys() {
        if KEPT.contains(&key.as_str()) {
            return refuse(&format!("{key} is kept by the drawing and cannot be set"));
        }
        if SKELETON_ONLY.contains(&key.as_str()) {
            return refuse(&format!(
                "{key} is only for new elements; delete this one and add it again"
            ));
        }
    }
    numbers(props).map_err(DrawingError::Props)?;
    if target.kind() == STICKY_NOTE
        && (props.contains_key(LABEL) || SIZE.iter().any(|key| props.contains_key(*key)))
    {
        return Err(DrawingError::Unsupported(STICKY_NOTES.to_owned()));
    }
    if target.container_id().is_some() && GEOMETRY.iter().any(|key| props.contains_key(*key)) {
        return refuse(PLACED_LABEL);
    }
    if let Some(points) = props.get(POINTS) {
        if !target.is_linear() {
            return refuse("only lines and arrows have points");
        }
        points_of(points).map_err(DrawingError::Props)?;
    }
    if let Some(text) = props.get(TEXT_FIELD) {
        if target.kind() != TEXT {
            return refuse(
                "only text elements have text; give a shape's or an arrow's text as its label",
            );
        }
        if !text.is_string() {
            return refuse("text must be a string");
        }
        bounded_text(Some(text))?;
    }
    if let Some(frame) = props.get(FRAME_ID).filter(|frame| !frame.is_null()) {
        let framed = frame
            .as_str()
            .and_then(|frame| elements.get(frame))
            .is_some_and(|frame| matches!(frame.kind(), FRAME | MAGIC_FRAME));
        if !framed {
            return refuse("frameId must be null or the id of a frame");
        }
    }
    let Some(label) = props.get(LABEL) else {
        return Ok(());
    };
    if !CONTAINERS.contains(&target.kind()) {
        return refuse("only rectangles, ellipses, diamonds and arrows take a label");
    }
    match label {
        Value::Null | Value::String(_) => bounded_text(Some(label)),
        Value::Object(fields) => {
            if let Some(field) = fields
                .keys()
                .find(|field| !LABEL_FIELDS.contains(&field.as_str()))
            {
                return refuse(&format!(
                    "a label takes only {}, not {field}",
                    LABEL_FIELDS.join(", ")
                ));
            }
            numbers(fields).map_err(DrawingError::Props)?;
            bounded_text(fields.get(TEXT_FIELD))
        }
        _ => refuse("label must be its text, an object of label fields, or null to remove it"),
    }
}

/// Sets, changes or removes the container's label, then measures and places it.
fn relabel(
    elements: &mut Elements,
    metrics: &Metrics,
    container_id: &str,
    label_id: Option<&str>,
    change: &Value,
) -> Result<(), DrawingError> {
    let fields = match change {
        Value::String(text) if !text.is_empty() => {
            Map::from_iter([(TEXT_FIELD.to_owned(), change.clone())])
        }
        Value::Object(fields) => fields.clone(),
        _ => {
            return match label_id {
                Some(label_id) => remove(elements, &[label_id.to_owned()]),
                None => Ok(()),
            };
        }
    };
    let on_arrow = elements.get(container_id).is_some_and(Element::is_arrow);
    let label_id = match label_id.and_then(|id| elements.get_mut(id)) {
        Some(label) => {
            for (key, value) in &fields {
                match key.as_str() {
                    TEXT_FIELD => {
                        label.set(TEXT_FIELD, value.clone());
                        label.set("originalText", value.clone());
                    }
                    LABEL_POSITION => {
                        label.set(LABEL_POSITION, text::label_position(on_arrow, Some(value)))
                    }
                    _ => label.set(key, value.clone()),
                }
            }
            label.id().to_owned()
        }
        None => {
            if !fields
                .get(TEXT_FIELD)
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty())
            {
                return Err(DrawingError::Props(NEW_LABEL_TEXT.to_owned()));
            }
            text::add_label(
                elements,
                metrics,
                container_id,
                &fields,
                Placement::AfterContainer,
            )?
        }
    };
    text::redraw(elements, metrics, &label_id)
}

/// Stores every arrow label where the editor draws it, which it works out from the arrow.
fn place_arrow_labels(elements: &mut Elements) {
    let placed: Vec<(String, [f64; 2])> = elements
        .list()
        .iter()
        .filter(|element| element.is_arrow() && !element.is_deleted())
        .filter_map(|arrow| {
            let label = elements.get(&arrow.bound_text_id()?)?;
            Some((label.id().to_owned(), linear::label_position(arrow, label)))
        })
        .collect();
    for (id, [x, y]) in placed {
        if let Some(label) = elements.get_mut(&id) {
            label.set_num("x", x);
            label.set_num("y", y);
        }
    }
}

/// Removes the elements and their labels, and what referred to them: bindings, bound element
/// entries and frame membership.
fn remove(elements: &mut Elements, ids: &[String]) -> Result<(), DrawingError> {
    let mut doomed = HashSet::new();
    for id in ids {
        let element = elements
            .get(id)
            .ok_or_else(|| DrawingError::UnknownId(id.clone()))?;
        doomed.insert(id.clone());
        doomed.extend(
            element
                .bound_elements()
                .into_iter()
                .filter(|(_, kind)| kind == TEXT)
                .map(|(id, _)| id),
        );
    }
    let labels: Vec<String> = elements
        .list()
        .iter()
        .filter(|element| {
            element
                .container_id()
                .is_some_and(|container| doomed.contains(container))
        })
        .map(|element| element.id().to_owned())
        .collect();
    doomed.extend(labels);
    if doomed.is_empty() {
        return Ok(());
    }
    for element in elements.list_mut() {
        if doomed.contains(element.id()) {
            continue;
        }
        for end in End::BOTH {
            if element
                .binding(end)
                .is_some_and(|binding| doomed.contains(&binding.element_id))
            {
                element.set_binding(end, None);
            }
        }
        for (id, _) in element.bound_elements() {
            if doomed.contains(&id) {
                element.remove_bound(&id);
            }
        }
        if element
            .str(FRAME_ID)
            .is_some_and(|frame| doomed.contains(frame))
        {
            element.set(FRAME_ID, Value::Null);
        }
    }
    elements.retain(|element| !doomed.contains(element.id()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;
    use test_case::test_case;

    use super::super::MAX_TEXT_BYTES;
    use super::super::slides::{
        BAD_CUSTOM_DATA, BAD_HIDDEN, BAD_SLIDE_DATA, BAD_STEP, NOT_A_FRAME, STEP_ON_A_FRAME,
        STEP_ON_A_LABEL,
    };
    use super::*;

    const GOLDEN: &str = include_str!("testdata/golden.json");
    const FIXTURE: &str = include_str!("testdata/excalidraw-com.excalidraw");
    const FIXTURE_NAME: &str = "excalidraw-com.excalidraw";
    /// Fields that differ run to run: random, timed, or counting the editor's internal changes.
    const VOLATILE: [&str; 5] = ["seed", "versionNonce", "updated", "created", "version"];
    /// How far a number may be from the editor's: text is measured to it, and arrows placed.
    const TOLERANCE: f64 = 0.01;
    const CASES: [&str; 26] = [
        "rectangle-defaults",
        "rectangle-label",
        "rectangle-label-wraps",
        "rectangle-sized-by-label",
        "label-long-word",
        "ellipse-two-lines",
        "diamond-label",
        "label-aligned",
        "text-standalone",
        "text-families",
        "text-aligned-multiline",
        "text-tabs-blank-lines",
        "label-cjk",
        "label-cjk-wraps",
        "arrow-bound-label",
        "arrow-bound-diagonal",
        "arrow-bound-start",
        "arrow-bound-end-ellipse",
        "arrow-creates-ends",
        "arrow-label-unbound",
        "arrow-round-label",
        "arrow-free-heads",
        "line-polyline",
        "styles-and-groups",
        "frame-children",
        "frame-arrow",
    ];
    const EDITS: [&str; 5] = [
        "move-bound-shape",
        "move-fixture-box",
        "resize-labeled-container",
        "edit-label",
        "edit-arrow-label",
    ];

    #[derive(Deserialize)]
    struct Golden {
        cases: Vec<Case>,
        edits: Vec<Edit>,
    }

    #[derive(Deserialize)]
    struct Case {
        name: String,
        skeleton: Vec<Value>,
        elements: Vec<Value>,
    }

    #[derive(Deserialize)]
    struct Edit {
        name: String,
        base: String,
        id: String,
        props: Map<String, Value>,
        elements: Vec<Value>,
    }

    fn golden() -> Golden {
        serde_json::from_str(GOLDEN).expect("golden.json parses")
    }

    fn case(golden: &Golden, name: &str) -> (Scene, HashSet<String>) {
        let case = golden
            .cases
            .iter()
            .find(|case| case.name == name)
            .expect("the case is in golden.json");
        let (scene, _) = create(&case.skeleton, None).expect("the skeleton expands");
        let given = case
            .skeleton
            .iter()
            .filter_map(|skeleton| skeleton["id"].as_str())
            .map(str::to_owned)
            .collect();
        (scene, given)
    }

    /// The elements as `golden.ts` normalizes them: no volatile fields, and the ids generated for
    /// labels and for the shapes arrows create named after what they belong to.
    fn normalized(scene: &Scene, given: &HashSet<String>) -> Vec<Value> {
        let list = scene.elements().list();
        let mut names: HashMap<String, String> = HashMap::new();
        for arrow in list.iter().filter(|element| element.is_arrow()) {
            for (end, suffix) in [(End::Start, "start"), (End::End, "end")] {
                if let Some(binding) = arrow
                    .binding(end)
                    .filter(|binding| !given.contains(&binding.element_id))
                {
                    names.insert(binding.element_id, format!("{}:{suffix}", arrow.id()));
                }
            }
        }
        for element in list {
            if let Some(container) = element.container_id() {
                let name = format!(
                    "{}:label",
                    names.get(container).map_or(container, String::as_str)
                );
                names.insert(element.id().to_owned(), name);
            }
        }
        let name = |id: &Value| match id.as_str() {
            Some(id) => Value::from(names.get(id).map_or(id, String::as_str)),
            None => id.clone(),
        };
        let renamed = |key: &str, value: &Value| -> Value {
            let mut value = value.clone();
            match (key, &mut value) {
                ("id" | "containerId" | "frameId", _) => return name(&value),
                ("boundElements", Value::Array(bound)) => bound
                    .iter_mut()
                    .for_each(|entry| entry["id"] = name(&entry["id"])),
                ("startBinding" | "endBinding", Value::Object(binding)) => {
                    let id = name(&binding["elementId"]);
                    binding.insert("elementId".to_owned(), id);
                }
                _ => {}
            }
            value
        };
        list.iter()
            .map(|element| {
                element
                    .as_map()
                    .iter()
                    .filter(|(key, _)| !VOLATILE.contains(&key.as_str()))
                    .map(|(key, value)| (key.clone(), renamed(key, value)))
                    .collect()
            })
            .collect()
    }

    fn assert_close(actual: &Value, expected: &Value, at: &str) {
        match (actual, expected) {
            (Value::Number(actual), Value::Number(expected)) => {
                let (actual, expected) = (
                    actual.as_f64().unwrap_or(f64::NAN),
                    expected.as_f64().unwrap_or(f64::NAN),
                );
                assert!(
                    (actual - expected).abs() <= TOLERANCE,
                    "{at}: {actual} is not {expected}"
                );
            }
            (Value::Array(actual), Value::Array(expected)) => {
                assert_eq!(
                    actual.len(),
                    expected.len(),
                    "{at}: {actual:?} is not {expected:?}"
                );
                for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
                    let at = match actual["id"].as_str() {
                        Some(id) => format!("{at} {id}"),
                        None => format!("{at}[{index}]"),
                    };
                    assert_close(actual, expected, &at);
                }
            }
            (Value::Object(actual), Value::Object(expected)) => {
                assert_eq!(
                    actual.keys().collect::<Vec<_>>(),
                    expected.keys().collect::<Vec<_>>(),
                    "{at}: the fields differ"
                );
                for (key, value) in actual {
                    assert_close(value, &expected[key], &format!("{at}.{key}"));
                }
            }
            _ => assert_eq!(actual, expected, "{at}"),
        }
    }

    #[test_case("rectangle-defaults")]
    #[test_case("rectangle-label")]
    #[test_case("rectangle-label-wraps")]
    #[test_case("rectangle-sized-by-label")]
    #[test_case("label-long-word")]
    #[test_case("ellipse-two-lines")]
    #[test_case("diamond-label")]
    #[test_case("label-aligned")]
    #[test_case("text-standalone")]
    #[test_case("text-families")]
    #[test_case("text-aligned-multiline")]
    #[test_case("text-tabs-blank-lines")]
    #[test_case("label-cjk")]
    #[test_case("label-cjk-wraps")]
    #[test_case("arrow-bound-label")]
    #[test_case("arrow-bound-diagonal")]
    #[test_case("arrow-bound-start")]
    #[test_case("arrow-bound-end-ellipse")]
    #[test_case("arrow-creates-ends")]
    #[test_case("arrow-label-unbound")]
    #[test_case("arrow-round-label")]
    #[test_case("arrow-free-heads")]
    #[test_case("line-polyline")]
    #[test_case("styles-and-groups")]
    #[test_case("frame-children")]
    #[test_case("frame-arrow")]
    fn skeletons_expand_as_the_pinned_editor_expands_them(name: &str) {
        let golden = golden();
        let (scene, given) = case(&golden, name);
        let expected = &golden
            .cases
            .iter()
            .find(|case| case.name == name)
            .expect("the case")
            .elements;
        assert_close(
            &Value::from(normalized(&scene, &given)),
            &Value::from(expected.clone()),
            name,
        );
    }

    #[test_case("move-bound-shape")]
    #[test_case("move-fixture-box")]
    #[test_case("resize-labeled-container")]
    #[test_case("edit-label")]
    #[test_case("edit-arrow-label")]
    fn edits_land_where_the_pinned_editor_puts_them(name: &str) {
        let golden = golden();
        let edit = golden
            .edits
            .iter()
            .find(|edit| edit.name == name)
            .expect("the edit is in golden.json");
        let (mut scene, given) = match edit.base == FIXTURE_NAME {
            true => {
                let scene = Scene::parse(FIXTURE).expect("the fixture parses");
                let ids = scene
                    .elements()
                    .list()
                    .iter()
                    .map(|element| element.id().to_owned())
                    .collect();
                (scene, ids)
            }
            false => case(&golden, &edit.base),
        };
        let change = scene
            .update(&edit.id, &edit.props)
            .expect("the edit applies");
        assert!(
            change.added.is_empty() && change.removed.is_empty() && !change.updated.is_empty(),
            "{change:?}"
        );
        assert_close(
            &Value::from(normalized(&scene, &given)),
            &Value::from(edit.elements.clone()),
            name,
        );
    }

    #[test]
    fn every_golden_case_and_edit_is_tested() {
        let golden = golden();
        let cases: Vec<&str> = golden.cases.iter().map(|case| case.name.as_str()).collect();
        let edits: Vec<&str> = golden.edits.iter().map(|edit| edit.name.as_str()).collect();
        assert_eq!(
            (cases.as_slice(), edits.as_slice()),
            (CASES.as_slice(), EDITS.as_slice())
        );
    }

    fn drawing(elements: Value) -> Scene {
        let elements = elements.as_array().cloned().unwrap_or_default();
        create(&elements, None).expect("the drawing is created").0
    }

    fn element<'a>(scene: &'a Scene, id: &str) -> &'a Element {
        scene.elements().get(id).expect("the element exists")
    }

    fn props(props: Value) -> Map<String, Value> {
        props.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn an_update_keeps_the_id_and_bumps_the_version() {
        let mut scene = drawing(json!([{ "type": "rectangle", "id": "r", "x": 0, "y": 0 }]));
        let nonce = element(&scene, "r").get("versionNonce").cloned();
        let change = scene
            .update("r", &props(json!({ "backgroundColor": "#ffc9c9" })))
            .expect("the update applies");
        let updated = element(&scene, "r");
        assert_eq!(change.updated, ["r"]);
        assert_eq!(updated.num("version"), Some(2.0));
        assert_ne!(updated.get("versionNonce").cloned(), nonce);
        assert_eq!(updated.str("backgroundColor"), Some("#ffc9c9"));
    }

    #[test]
    fn an_update_that_changes_nothing_bumps_nothing() {
        let mut scene = drawing(json!([{ "type": "rectangle", "id": "r", "x": 10, "y": 0 }]));
        let change = scene
            .update("r", &props(json!({ "x": 10 })))
            .expect("the update applies");
        assert_eq!(change, Change::default());
    }

    #[test]
    fn deleting_a_shape_unbinds_its_arrows() {
        let mut scene = drawing(json!([
            { "type": "rectangle", "id": "a", "x": 0, "y": 0, "width": 100, "height": 60, "label": { "text": "A" } },
            { "type": "rectangle", "id": "b", "x": 300, "y": 0, "width": 100, "height": 60 },
            { "type": "arrow", "id": "ab", "x": 100, "y": 30, "points": [[0, 0], [200, 0]], "start": { "id": "a" }, "end": { "id": "b" } },
        ]));
        let label = element(&scene, "a").bound_text_id().expect("a has a label");
        let change = scene.delete(&["a".to_owned()]).expect("the delete applies");
        assert_eq!(change.removed, ["a".to_owned(), label]);
        assert_eq!(change.updated, ["ab"]);
        let arrow = element(&scene, "ab");
        assert_eq!(arrow.binding(End::Start), None);
        assert!(arrow.binding(End::End).is_some());
    }

    #[test]
    fn deleting_an_arrow_takes_its_label_and_leaves_its_shapes() {
        let mut scene = drawing(json!([
            { "type": "rectangle", "id": "a", "x": 0, "y": 0, "width": 100, "height": 60 },
            { "type": "arrow", "id": "out", "x": 100, "y": 30, "points": [[0, 0], [200, 0]], "start": { "id": "a" }, "label": { "text": "out" } },
        ]));
        scene
            .delete(&["out".to_owned()])
            .expect("the delete applies");
        assert_eq!(scene.elements().len(), 1);
        assert!(element(&scene, "a").bound_elements().is_empty());
    }

    #[test]
    fn an_arrow_binds_to_a_shape_already_in_the_drawing() {
        let mut scene = drawing(
            json!([{ "type": "rectangle", "id": "a", "x": 0, "y": 0, "width": 100, "height": 60 }]),
        );
        let change = scene
            .add(&[json!({ "type": "arrow", "id": "in", "x": -200, "y": 30, "points": [[0, 0], [200, 0]], "end": { "id": "a" } })])
            .expect("the arrow is added");
        assert_eq!(
            (change.added, change.updated),
            (vec!["in".to_owned()], vec!["a".to_owned()])
        );
        assert_eq!(
            element(&scene, "a").bound_elements(),
            [("in".to_owned(), "arrow".to_owned())]
        );
        assert_eq!(
            element(&scene, "in")
                .binding(End::End)
                .map(|binding| binding.element_id),
            Some("a".to_owned())
        );
    }

    #[test_case(json!({ "x": 100, "y": 30, "points": [[0, 0], [100, 200]] }), End::End, "b" ; "its_end_pointing_away")]
    #[test_case(json!({ "x": 150, "y": 200, "points": [[0, 0], [150, -170]] }), End::Start, "a" ; "its_start_pointing_away")]
    fn an_end_whose_line_misses_its_shape_is_left_unbound_and_listed(
        placement: Value,
        missed: End,
        shape: &str,
    ) {
        let mut scene = drawing(json!([
            { "type": "rectangle", "id": "a", "x": 0, "y": 0, "width": 100, "height": 60 },
            { "type": "ellipse", "id": "b", "x": 300, "y": 0, "width": 100, "height": 60 },
        ]));
        let mut arrow =
            json!({ "type": "arrow", "id": "ab", "start": { "id": "a" }, "end": { "id": "b" } });
        arrow
            .as_object_mut()
            .expect("an arrow skeleton is an object")
            .extend(props(placement));
        let change = scene.add(&[arrow]).expect("the arrow is added");
        assert_eq!(
            change.unbound,
            [Unbound {
                arrow: "ab".to_owned(),
                end: missed,
                element: shape.to_owned(),
            }]
        );
        let arrow = element(&scene, "ab");
        assert_eq!(arrow.binding(missed), None);
        assert!(arrow.binding(missed.other()).is_some());
        assert!(element(&scene, shape).bound_elements().is_empty());
    }

    #[test]
    fn excalidraw_mcp_bindings_bind_as_start_and_end_do() {
        let shapes = json!([
            { "type": "rectangle", "id": "a", "x": 0, "y": 0, "width": 100, "height": 60 },
            { "type": "ellipse", "id": "b", "x": 300, "y": 100, "width": 100, "height": 60 },
        ]);
        let arrow = |ends: Value| {
            let mut skeleton = json!({ "type": "arrow", "id": "ab", "x": 100, "y": 30, "points": [[0, 0], [200, 100]] });
            skeleton
                .as_object_mut()
                .expect("an arrow skeleton is an object")
                .extend(props(ends));
            skeleton
        };
        let mut given = drawing(shapes.clone());
        given
            .add(&[arrow(
                json!({ "start": { "id": "a" }, "end": { "id": "b" } }),
            )])
            .expect("the arrow is added");
        let mut aliased = drawing(shapes);
        let change = aliased
            .add(&[arrow(json!({
                "startBinding": { "elementId": "a", "fixedPoint": [1, 0.5] },
                "endBinding": { "elementId": "b" },
            }))])
            .expect("the arrow is added");
        assert_eq!(change.ignored, ["elements[0].startBinding.fixedPoint"]);
        let (given, aliased) = (element(&given, "ab"), element(&aliased, "ab"));
        for end in End::BOTH {
            assert!(aliased.binding(end).is_some());
            assert_eq!(aliased.binding(end), given.binding(end));
        }
        assert_eq!(aliased.get(POINTS), given.get(POINTS));
    }

    #[test]
    fn added_elements_are_ordered_after_the_drawing() {
        let mut scene = drawing(
            json!([{ "type": "rectangle", "id": "a" }, { "type": "rectangle", "id": "b" }]),
        );
        scene
            .add(&[json!({ "type": "ellipse", "id": "c" })])
            .expect("the ellipse is added");
        let keys: Vec<&str> = scene
            .elements()
            .list()
            .iter()
            .filter_map(|element| element.str("index"))
            .collect();
        assert_eq!(keys, ["a0", "a1", "a2"]);
    }

    /// The ids of `scene`'s elements in file order, once their order keys are checked to ascend.
    fn ordered_ids(scene: &Scene) -> Vec<&str> {
        let list = scene.elements().list();
        let keys: Vec<&str> = list
            .iter()
            .filter_map(|element| element.str("index"))
            .collect();
        assert_eq!(keys.len(), list.len(), "every element has a key");
        assert!(
            keys.windows(2).all(|pair| pair[0] < pair[1]),
            "{keys:?} are out of order"
        );
        list.iter().map(Element::id).collect()
    }

    #[test]
    fn a_created_frame_goes_after_its_children() {
        let scene = drawing(json!([
            { "type": "frame", "id": "f", "children": ["a", "b"] },
            { "type": "rectangle", "id": "a" },
            { "type": "rectangle", "id": "b", "x": 200 },
            { "type": "ellipse", "id": "c", "x": 900 },
        ]));
        assert_eq!(ordered_ids(&scene), ["a", "b", "f", "c"]);
    }

    #[test]
    fn a_frame_given_its_size_keeps_its_box_around_its_children() {
        let scene = drawing(json!([
            { "type": "frame", "id": "f", "x": 0, "y": 0, "width": 500, "height": 300, "children": ["a"] },
            { "type": "rectangle", "id": "a", "x": 100, "y": 100 },
        ]));
        let frame = element(&scene, "f");
        assert_eq!(
            [frame.x(), frame.y(), frame.width(), frame.height()],
            [0.0, 0.0, 500.0, 300.0]
        );
    }

    #[test]
    fn slide_settings_are_updated_in_custom_data_and_removed_with_null() {
        let mut scene = drawing(json!([
            { "type": "frame", "id": "f", "x": 0, "y": 0, "width": 160, "height": 90, "children": [], "customData": { "owner": "me" } },
            { "type": "rectangle", "id": "r", "x": 10, "y": 10, "step": 1 },
        ]));
        scene
            .update(
                "f",
                &props(json!({ "notes": "Say hi", "transition": "fade" })),
            )
            .expect("the frame takes notes");
        scene
            .update("r", &props(json!({ "step": null })))
            .expect("the step is removed");
        assert_eq!(
            element(&scene, "f").get(CUSTOM_DATA),
            Some(&json!({ "owner": "me", "slide": { "notes": "Say hi", "transition": "fade" } }))
        );
        assert_eq!(element(&scene, "r").get(CUSTOM_DATA), None);
    }

    #[test_case(json!({ "customData": { "owner": "me" }, "step": 2 }); "custom_data_first")]
    #[test_case(json!({ "step": 2, "customData": { "owner": "me" } }); "settings_first")]
    fn settings_land_in_the_custom_data_given_beside_them(given: Value) {
        let mut scene = drawing(json!([{ "type": "rectangle", "id": "r" }]));
        scene
            .update("r", &props(given))
            .expect("the settings are set");
        assert_eq!(
            element(&scene, "r").get(CUSTOM_DATA),
            Some(&json!({ "owner": "me", "slide": { "step": 2 } }))
        );
    }

    #[test_case("r", json!({ "notes": "Hi" }) => format!("notes {NOT_A_FRAME}"); "notes_on_a_shape")]
    #[test_case("f", json!({ "hidden": "yes" }) => BAD_HIDDEN.to_owned(); "hidden_not_a_flag")]
    #[test_case("r", json!({ "step": 0 }) => BAD_STEP.to_owned(); "step_zero")]
    #[test_case("f", json!({ "step": 1 }) => STEP_ON_A_FRAME.to_owned(); "step_on_a_frame")]
    #[test_case("l", json!({ "step": 1 }) => STEP_ON_A_LABEL.to_owned(); "step_on_a_label")]
    #[test_case("s", json!({ "step": 1 }) => BAD_SLIDE_DATA.to_owned(); "slide_data_not_an_object")]
    #[test_case("r", json!({ "customData": { "slide": 3 } }) => BAD_SLIDE_DATA.to_owned(); "given_slide_data_not_an_object")]
    #[test_case("r", json!({ "step": 1, "customData": "mine" }) => BAD_CUSTOM_DATA.to_owned(); "custom_data_not_an_object")]
    fn wrong_slide_settings_are_refused(id: &str, given: Value) -> String {
        let mut scene = drawing(json!([
            { "type": "frame", "id": "f", "x": 0, "y": 0, "width": 160, "height": 90, "children": [] },
            { "type": "rectangle", "id": "r", "label": { "text": "Hi" } },
            { "type": "rectangle", "id": "s", "x": 500 },
        ]));
        scene
            .elements
            .get_mut("s")
            .expect("s is there")
            .set(CUSTOM_DATA, json!({ "slide": "x" }));
        let label = element(&scene, "r").bound_text_id().expect("r has a label");
        let id = if id == "l" { label.as_str() } else { id };
        match scene.update(id, &props(given)).map(|_| ()) {
            Err(DrawingError::Props(problem)) => problem,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_added_frame_goes_after_its_children() {
        let mut scene = drawing(json!([{ "type": "ellipse", "id": "x" }]));
        scene
            .add(&[
                json!({ "type": "frame", "id": "f", "children": ["a"] }),
                json!({ "type": "rectangle", "id": "a" }),
            ])
            .expect("the frame is added");
        assert_eq!(ordered_ids(&scene), ["x", "a", "f"]);
    }

    #[test]
    fn a_shape_updated_into_a_frame_goes_before_it() {
        let mut scene = drawing(json!([
            { "type": "frame", "id": "f", "children": ["a"] },
            { "type": "rectangle", "id": "a" },
            { "type": "rectangle", "id": "b", "x": 50 },
        ]));
        scene
            .update("b", &props(json!({ "frameId": "f" })))
            .expect("the shape moves into the frame");
        assert_eq!(ordered_ids(&scene), ["a", "b", "f"]);
    }

    #[test]
    fn deleting_a_child_keeps_its_frame_after_the_rest() {
        let mut scene = drawing(json!([
            { "type": "frame", "id": "f", "children": ["a", "b"] },
            { "type": "rectangle", "id": "a" },
            { "type": "rectangle", "id": "b", "x": 200 },
        ]));
        scene
            .delete(&["a".to_owned()])
            .expect("the child is deleted");
        assert_eq!(ordered_ids(&scene), ["b", "f"]);
    }

    #[test]
    fn a_camera_update_is_returned_and_never_written() {
        let (scene, change) = create(
            &[
                json!({ "type": "cameraUpdate", "x": 0, "y": 0, "width": 800, "height": 600 }),
                json!({ "type": "rectangle", "id": "r" }),
            ],
            None,
        )
        .expect("the drawing is created");
        assert_eq!(
            change.camera,
            Some(Camera {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0
            })
        );
        assert_eq!(scene.elements().len(), 1);
    }

    #[test]
    fn delete_entries_delete_before_anything_is_added() {
        let mut scene = drawing(
            json!([{ "type": "rectangle", "id": "a" }, { "type": "rectangle", "id": "b" }]),
        );
        let change = scene
            .add(&[
                json!({ "type": "delete", "ids": "a, b" }),
                json!({ "type": "diamond", "id": "c" }),
            ])
            .expect("the change applies");
        assert_eq!(
            (change.added, change.removed),
            (vec!["c".to_owned()], vec!["a".to_owned(), "b".to_owned()])
        );
    }

    #[test_case(json!({ "type": "stickynote" }); "sticky_note")]
    #[test_case(json!({ "type": "image", "fileId": "f" }); "image")]
    #[test_case(json!({ "type": "arrow", "elbowed": true }); "elbow_arrow")]
    #[test_case(json!({ "type": "restoreCheckpoint", "id": "c" }); "checkpoint")]
    fn skeletons_this_build_cannot_make_are_unsupported(skeleton: Value) {
        assert!(matches!(
            create(&[skeleton], None),
            Err(DrawingError::Unsupported(_))
        ));
    }

    #[test_case(json!([{ "type": "spline" }]); "unknown_type")]
    #[test_case(json!([{ "type": "line", "label": { "text": "x" } }]); "label_on_a_line")]
    #[test_case(json!([{ "type": "rectangle", "start": { "id": "a" } }]); "start_on_a_shape")]
    #[test_case(json!([{ "type": "rectangle", "x": "10" }]); "text_for_a_number")]
    #[test_case(json!([{ "type": "line", "points": [[0, 0]] }]); "one_point")]
    #[test_case(json!([{ "type": "frame", "children": [] }]); "frame_with_no_box")]
    #[test_case(json!([{ "type": "cameraUpdate", "x": 0, "y": 0, "width": 0, "height": 10 }]); "flat_camera")]
    #[test_case(json!([{ "type": "delete" }]); "delete_without_ids")]
    #[test_case(json!([{ "type": "rectangle", "id": "a" }, { "type": "arrow", "start": { "id": "a" }, "startBinding": { "elementId": "a" } }]); "an_end_and_its_alias")]
    #[test_case(json!([{ "type": "rectangle", "endBinding": { "elementId": "a" } }]); "a_binding_on_a_shape")]
    #[test_case(json!([{ "type": "arrow", "endBinding": { "fixedPoint": [0, 0] } }]); "a_binding_to_no_element")]
    #[test_case(json!([{ "type": "arrow", "startBinding": "a" }]); "a_binding_that_is_no_object")]
    fn malformed_skeletons_are_refused(skeletons: Value) {
        let skeletons = skeletons.as_array().cloned().unwrap_or_default();
        assert!(matches!(
            create(&skeletons, None),
            Err(DrawingError::Skeleton(_))
        ));
    }

    #[test]
    fn ids_are_never_reused() {
        let mut scene = drawing(json!([{ "type": "rectangle", "id": "a" }]));
        let reused = scene.add(&[json!({ "type": "ellipse", "id": "a" })]);
        assert_eq!(reused, Err(DrawingError::DuplicateId("a".to_owned())));
    }

    #[test]
    fn texts_past_the_bound_are_refused() {
        let text = "x".repeat(MAX_TEXT_BYTES + 1);
        let created = create(&[json!({ "type": "text", "text": text })], None);
        assert_eq!(
            created.err(),
            Some(DrawingError::TextTooLong {
                size: MAX_TEXT_BYTES + 1
            })
        );
    }

    #[test_case(json!({ "id": "other" }); "id")]
    #[test_case(json!({ "boundElements": [] }); "bound_elements")]
    #[test_case(json!({ "end": { "id": "b" } }); "rebinding")]
    #[test_case(json!({ "text": "x" }); "text_on_a_shape")]
    #[test_case(json!({ "points": [[0, 0], [1, 1]] }); "points_on_a_shape")]
    #[test_case(json!({ "frameId": "nowhere" }); "frame_that_is_not_one")]
    fn updates_that_would_break_the_drawing_are_refused(change: Value) {
        let mut scene = drawing(json!([{ "type": "rectangle", "id": "a" }]));
        assert!(matches!(
            scene.update("a", &props(change)),
            Err(DrawingError::Props(_))
        ));
    }

    #[test]
    fn a_label_moves_only_with_its_container() {
        let mut scene =
            drawing(json!([{ "type": "rectangle", "id": "a", "label": { "text": "A" } }]));
        let label = element(&scene, "a").bound_text_id().expect("a has a label");
        let moved = scene.update(&label, &props(json!({ "x": 50 })));
        assert_eq!(moved, Err(DrawingError::Props(PLACED_LABEL.to_owned())));
    }

    #[test]
    fn sticky_notes_are_not_resized() {
        let mut scene = Scene::parse(FIXTURE).expect("the fixture parses");
        let note = scene
            .elements()
            .list()
            .iter()
            .find(|element| element.kind() == STICKY_NOTE)
            .map(|note| note.id().to_owned())
            .expect("the fixture has a sticky note");
        let resized = scene.update(&note, &props(json!({ "width": 400 })));
        assert_eq!(
            resized,
            Err(DrawingError::Unsupported(STICKY_NOTES.to_owned()))
        );
    }

    #[test]
    fn a_new_label_goes_right_after_its_shape() {
        let mut scene = drawing(
            json!([{ "type": "rectangle", "id": "a" }, { "type": "rectangle", "id": "b" }]),
        );
        scene
            .update("a", &props(json!({ "label": "A" })))
            .expect("the label is added");
        let kinds: Vec<&str> = scene.elements().list().iter().map(Element::kind).collect();
        assert_eq!(kinds, ["rectangle", TEXT, "rectangle"]);
        let keys: Vec<&str> = scene
            .elements()
            .list()
            .iter()
            .filter_map(|element| element.str("index"))
            .collect();
        assert!(
            keys.windows(2).all(|pair| pair[0] < pair[1]),
            "{keys:?} are out of order"
        );
    }

    #[test]
    fn an_empty_label_removes_it() {
        let mut scene =
            drawing(json!([{ "type": "rectangle", "id": "a", "label": { "text": "A" } }]));
        let change = scene
            .update("a", &props(json!({ "label": "" })))
            .expect("the label is removed");
        assert_eq!(change.removed.len(), 1);
        assert!(element(&scene, "a").bound_elements().is_empty());
    }

    #[test_case("ab", json!(2), json!(1); "an_arrow_label_stays_on_its_path")]
    #[test_case("ab", Value::Null, json!(0.5); "an_arrow_label_without_one_goes_to_the_middle")]
    #[test_case("a", json!(0.2), Value::Null; "a_shape_label_has_none")]
    fn label_positions_are_kept_as_restore_keeps_them(
        container: &str,
        given: Value,
        expected: Value,
    ) {
        let mut scene = drawing(json!([
            { "type": "rectangle", "id": "a", "x": 0, "y": 0, "width": 100, "height": 60, "label": { "text": "A" } },
            { "type": "arrow", "id": "ab", "x": 100, "y": 30, "points": [[0, 0], [200, 0]], "label": { "text": "calls" } },
        ]));
        scene
            .update(
                container,
                &props(json!({ "label": { "labelPosition": given } })),
            )
            .expect("the label is updated");
        let label = element(&scene, container)
            .bound_text_id()
            .expect("the container has a label");
        assert_eq!(element(&scene, &label).get(LABEL_POSITION), Some(&expected));
    }

    #[test]
    fn read_only_drawings_refuse_every_write() {
        let text = json!({ "type": "excalidraw", "version": 2, "elements": [{ "id": "s", "type": "spline" }] }).to_string();
        let mut scene = Scene::parse(&text).expect("the drawing parses");
        assert!(matches!(
            scene.add(&[json!({ "type": "rectangle" })]),
            Err(DrawingError::ReadOnly(_))
        ));
        assert!(matches!(
            scene.delete(&["s".to_owned()]),
            Err(DrawingError::ReadOnly(_))
        ));
    }
}
