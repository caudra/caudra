//! Two versions of a drawing compared element by element, by the rules of the web's visual diff
//! (`caudra-serve/web/client/src/drawing/compare.ts`): elements pair by id, the first of several
//! sharing one counts, a deleted element counts as absent, fields every save rewrites are ignored,
//! and a change of stacking order alone counts as reordered. Fields are read as the file holds
//! them, not as restore fills them in, as the web reads them.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::{Map, Value};

use super::{capped, js_round, js_stringify, truthy};

/// Fields that change on every save without changing what an element draws.
const DELETED: &str = "isDeleted";
const IGNORED: [&str; 5] = ["seed", "versionNonce", "updated", "version", DELETED];
const ORDER: &str = "index";
const TEXTS: [&str; 3] = ["originalText", "text", "name"];
const STYLES: [(&str, &str); 14] = [
    ("strokeColor", "stroke colour"),
    ("backgroundColor", "fill colour"),
    ("fillStyle", "fill style"),
    ("strokeWidth", "stroke width"),
    ("strokeStyle", "stroke style"),
    ("roughness", "sloppiness"),
    ("opacity", "opacity"),
    ("roundness", "corners"),
    ("fontFamily", "font"),
    ("fontSize", "font size"),
    ("textAlign", "text alignment"),
    ("verticalAlign", "vertical alignment"),
    ("startArrowhead", "start arrowhead"),
    ("endArrowhead", "end arrowhead"),
];
const ROUNDNESS: &str = "roundness";
const PLACE: [&str; 2] = ["x", "y"];
const SIZE: [&str; 2] = ["width", "height"];
const PATH: &str = "points";
const ANGLE: &str = "angle";
const BINDINGS: [(&str, &str); 5] = [
    ("startBinding", "start"),
    ("endBinding", "end"),
    ("boundElements", "bound elements"),
    ("boundElementIds", "bound elements"),
    ("containerId", "container"),
];
const CONTAINER: &str = "containerId";
const FRAME: &str = "frameId";
const IMAGE_FILE: &str = "fileId";
const ID: &str = "id";
const TYPE: &str = "type";
const ELEMENTS: &str = "elements";
const APP_STATE: &str = "appState";
const BACKGROUND: &str = "viewBackgroundColor";
/// The other changed fields a change names before it counts the rest.
const MAX_NAMED_FIELDS: usize = 5;
const TURN: f64 = 360.0;
const HALF_TURN: f64 = 180.0;
const NONE: &str = "none";
const ROUND: &str = "round";
const SHARP: &str = "sharp";
pub const NOT_DRAWING: &str = "it is not an Excalidraw drawing";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Changed,
    Added,
    Removed,
    Reordered,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

/// One way an element present on both sides changed.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "aspect", rename_all = "lowercase")]
pub enum Detail {
    Text {
        old: String,
        new: String,
    },
    Style {
        field: &'static str,
        old: String,
        new: String,
    },
    Move {
        dx: f64,
        dy: f64,
    },
    Resize {
        old: Size,
        new: Size,
    },
    Reshape,
    Rotation {
        degrees: f64,
    },
    Binding {
        fields: Vec<&'static str>,
    },
    Frame {
        old: Option<String>,
        new: Option<String>,
    },
    Image,
    Order,
    Other {
        fields: Vec<String>,
        more: usize,
    },
}

/// An element that changed: its id and type, the text it or its label shows, and how it changed.
/// Text read from the file is capped.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ElementChange {
    pub id: String,
    pub kind: ChangeKind,
    #[serde(rename = "type")]
    pub element_type: String,
    pub label: Option<String>,
    pub details: Vec<Detail>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Background {
    pub old: String,
    pub new: String,
}

/// What changed between two versions of a drawing: every changed element, changed ones first,
/// then added, removed and reordered ones, and the canvas colour when it changed.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct DrawingChanges {
    pub changes: Vec<ElementChange>,
    pub background: Option<Background>,
}

impl DrawingChanges {
    pub fn count(&self, kind: ChangeKind) -> usize {
        self.changes
            .iter()
            .filter(|change| change.kind == kind)
            .count()
    }
}

/// A drawing file's elements and canvas colour, read without the gate a picture needs.
pub struct ParsedDrawing {
    elements: Vec<Map<String, Value>>,
    background: Option<Value>,
}

/// The elements and canvas colour of the drawing file `bytes`, refused with why when it is none.
pub fn parsed(bytes: &[u8]) -> Result<ParsedDrawing, String> {
    let document: Value =
        serde_json::from_slice(bytes).map_err(|error| format!("{NOT_DRAWING}: {error}"))?;
    let Value::Object(mut document) = document else {
        return Err(NOT_DRAWING.to_owned());
    };
    let Some(Value::Array(elements)) = document.remove(ELEMENTS) else {
        return Err(NOT_DRAWING.to_owned());
    };
    let background = match document.get_mut(APP_STATE) {
        Some(Value::Object(state)) => state.remove(BACKGROUND),
        _ => None,
    };
    let elements = elements
        .into_iter()
        .filter_map(|element| match element {
            Value::Object(fields) => Some(fields),
            _ => None,
        })
        .collect();
    Ok(ParsedDrawing {
        elements,
        background,
    })
}

type Fields = Map<String, Value>;

/// What changed from `old` to `new`, either absent where the file is.
pub fn compare(old: Option<&ParsedDrawing>, new: Option<&ParsedDrawing>) -> DrawingChanges {
    let before = by_id(old);
    let after = by_id(new);
    let labels = labels_of(
        before
            .iter()
            .chain(after.iter())
            .map(|(_, element)| *element),
    );
    let old_by_id: HashMap<&str, &Fields> = before.iter().copied().collect();
    let new_ids: HashSet<&str> = after.iter().map(|(id, _)| *id).collect();
    let mut changes = Vec::new();
    for &(id, element) in &after {
        match old_by_id.get(id) {
            None => changes.push(entry(id, ChangeKind::Added, element, &labels, Vec::new())),
            Some(was) => {
                let details = details_of(was, element);
                let kind = match details.as_slice() {
                    [] => continue,
                    [Detail::Order] => ChangeKind::Reordered,
                    _ => ChangeKind::Changed,
                };
                changes.push(entry(id, kind, element, &labels, details));
            }
        }
    }
    for &(id, element) in &before {
        if !new_ids.contains(id) {
            changes.push(entry(id, ChangeKind::Removed, element, &labels, Vec::new()));
        }
    }
    changes.sort_by_key(|change| change.kind);
    let background = match (old, new) {
        (Some(old), Some(new)) if !same(old.background.as_ref(), new.background.as_ref()) => {
            Some(Background {
                old: value_text(old.background.as_ref()),
                new: value_text(new.background.as_ref()),
            })
        }
        _ => None,
    };
    DrawingChanges {
        changes,
        background,
    }
}

/// Each element with an id by its id, in order, the first where several share one, as restore
/// keeps it, and deleted ones left out.
fn by_id(drawing: Option<&ParsedDrawing>) -> Vec<(&str, &Fields)> {
    let mut seen = HashSet::new();
    drawing
        .map_or(&[][..], |drawing| &drawing.elements)
        .iter()
        .filter_map(|element| Some((element.get(ID)?.as_str()?, element)))
        .filter(|(id, _)| seen.insert(*id))
        .filter(|(_, element)| !element.get(DELETED).is_some_and(truthy))
        .collect()
}

/// The text of each label by the id of the element it labels, a later one in place of an earlier.
fn labels_of<'a>(elements: impl Iterator<Item = &'a Fields>) -> HashMap<&'a str, &'a str> {
    elements
        .filter_map(|element| Some((element.get(CONTAINER)?.as_str()?, textual(element)?)))
        .collect()
}

fn entry(
    id: &str,
    kind: ChangeKind,
    element: &Fields,
    labels: &HashMap<&str, &str>,
    details: Vec<Detail>,
) -> ElementChange {
    let label = textual(element).or_else(|| labels.get(id).copied());
    ElementChange {
        id: capped(id),
        kind,
        element_type: capped(
            element
                .get(TYPE)
                .and_then(Value::as_str)
                .unwrap_or_default(),
        ),
        label: label.map(capped),
        details,
    }
}

/// The text `element` shows or names: what was typed, its wrapped text, or a frame's name.
fn textual(element: &Fields) -> Option<&str> {
    TEXTS
        .iter()
        .find_map(|field| element.get(*field).and_then(Value::as_str))
}

/// How `new` differs from `old`, the same element on each side.
fn details_of(old: &Fields, new: &Fields) -> Vec<Detail> {
    let differs = |field: &str| !same(old.get(field), new.get(field));
    let number =
        |element: &Fields, field: &str| element.get(field).and_then(Value::as_f64).unwrap_or(0.0);
    let mut details = Vec::new();
    if TEXTS.iter().any(|field| differs(field)) && textual(old) != textual(new) {
        details.push(Detail::Text {
            old: capped(textual(old).unwrap_or_default()),
            new: capped(textual(new).unwrap_or_default()),
        });
    }
    for (field, name) in STYLES {
        if differs(field) {
            details.push(Detail::Style {
                field: name,
                old: style_text(field, old.get(field)),
                new: style_text(field, new.get(field)),
            });
        }
    }
    if PLACE.iter().any(|field| differs(field)) {
        details.push(Detail::Move {
            dx: number(new, PLACE[0]) - number(old, PLACE[0]),
            dy: number(new, PLACE[1]) - number(old, PLACE[1]),
        });
    }
    let size = |element: &Fields| Size {
        width: number(element, SIZE[0]),
        height: number(element, SIZE[1]),
    };
    if SIZE.iter().any(|field| differs(field)) {
        details.push(Detail::Resize {
            old: size(old),
            new: size(new),
        });
    } else if differs(PATH) {
        details.push(Detail::Reshape);
    }
    if differs(ANGLE) {
        details.push(Detail::Rotation {
            degrees: turned(number(new, ANGLE) - number(old, ANGLE)),
        });
    }
    let mut bindings: Vec<&'static str> = Vec::new();
    for (field, name) in BINDINGS {
        if differs(field) && !bindings.contains(&name) {
            bindings.push(name);
        }
    }
    if !bindings.is_empty() {
        details.push(Detail::Binding { fields: bindings });
    }
    if differs(FRAME) {
        details.push(Detail::Frame {
            old: frame_id(old),
            new: frame_id(new),
        });
    }
    if differs(IMAGE_FILE) {
        details.push(Detail::Image);
    }
    let mut others: Vec<&str> = Vec::new();
    for field in old.keys().chain(new.keys()) {
        if !known(field) && differs(field) && !others.contains(&field.as_str()) {
            others.push(field);
        }
    }
    if !others.is_empty() {
        details.push(Detail::Other {
            fields: others
                .iter()
                .take(MAX_NAMED_FIELDS)
                .map(|field| capped(field))
                .collect(),
            more: others.len().saturating_sub(MAX_NAMED_FIELDS),
        });
    }
    if differs(ORDER) {
        details.push(Detail::Order);
    }
    details
}

/// Whether a detail above names `field`, or it says nothing of how the element looks.
fn known(field: &str) -> bool {
    IGNORED.contains(&field)
        || TEXTS.contains(&field)
        || STYLES.iter().any(|(style, _)| *style == field)
        || PLACE.contains(&field)
        || SIZE.contains(&field)
        || BINDINGS.iter().any(|(binding, _)| *binding == field)
        || [ORDER, PATH, ANGLE, FRAME, IMAGE_FILE, ID, TYPE].contains(&field)
}

fn frame_id(element: &Fields) -> Option<String> {
    element.get(FRAME).and_then(Value::as_str).map(capped)
}

/// `radians` as whole degrees between -180 and 180.
fn turned(radians: f64) -> f64 {
    let degrees = js_round(radians.to_degrees()) % TURN;
    let normal = match degrees {
        degrees if degrees > HALF_TURN => degrees - TURN,
        degrees if degrees <= -HALF_TURN => degrees + TURN,
        degrees => degrees,
    };
    normal + 0.0
}

fn style_text(field: &str, value: Option<&Value>) -> String {
    match field == ROUNDNESS {
        true if value.is_some_and(truthy) => ROUND.to_owned(),
        true => SHARP.to_owned(),
        false => value_text(value),
    }
}

/// A field's value as a change shows it: text as it is, anything else as JSON, capped.
pub fn value_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => NONE.to_owned(),
        Some(Value::String(text)) => capped(text),
        Some(value) => capped(&js_stringify(value)),
    }
}

/// Whether two JSON values hold the same, either absent where the field is.
fn same(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => same_value(a, b),
        _ => false,
    }
}

fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_value(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, value)| b.get(key).is_some_and(|other| same_value(value, other)))
        }
        (a, b) => a == b,
    }
}
