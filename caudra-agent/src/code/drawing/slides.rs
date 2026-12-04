//! A drawing's frames as the slides of a deck, in the order the web UI's Present shows them, and
//! the slide settings an element keeps in its `customData.slide`: a frame's `notes`, `hidden` and
//! `transition`, and any element's `step`. The web client's `slides.ts` holds the same rules, and
//! `testdata/slides-cases.json` holds the cases both check.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::{Map, Value};

use super::MAX_TEXT_BYTES;
use super::element::{ARROW, Element, FRAME, FRAME_ID, LINE, MAGIC_FRAME, STICKY_NOTE};
use super::geometry::Bounds;

pub const NOTES: &str = "notes";
pub const HIDDEN: &str = "hidden";
pub const TRANSITION: &str = "transition";
pub const STEP: &str = "step";
pub const SETTINGS: [&str; 4] = [NOTES, HIDDEN, TRANSITION, STEP];
/// The settings only a frame takes.
const FRAME_SETTINGS: [&str; 3] = [NOTES, HIDDEN, TRANSITION];
pub const TRANSITIONS: [&str; 4] = ["fade", "slide", "zoom", "none"];
const CUSTOM_DATA: &str = "customData";
const SLIDE_DATA: &str = "slide";
const LEGACY_LINE: &str = "draw";
const FREEDRAW: &str = "freedraw";
const PATHS: [&str; 4] = [LINE, LEGACY_LINE, ARROW, FREEDRAW];
/// A sticky note is at least this wide and tall, and this tall when nothing sets its height.
const STICKY_NOTE_MIN_SIZE: f64 = 75.0;
const STICKY_NOTE_SIZE: f64 = 250.0;
const NOT_A_FRAME: &str = "is a slide setting only frames take";
const BAD_NOTES: &str = "notes must be a string, or null to remove them";
const BAD_HIDDEN: &str = "hidden must be true or false, or null to remove it";
const BAD_TRANSITION: &str =
    "transition must be \"fade\", \"slide\", \"zoom\" or \"none\", or null to remove it";
const BAD_STEP: &str = "step must be a whole number from 1 up, or null to remove it";
const BAD_CUSTOM_DATA: &str = "customData must be an object to hold slide settings";

/// One frame of a drawing shown as a slide.
#[derive(Clone, Debug)]
pub struct Slide<'a> {
    pub frame: &'a Element,
    pub bounds: Bounds,
    /// The number the frame's name starts with, as in `1 Intro` or `2. Goals`.
    pub number: Option<u64>,
    pub settings: Settings,
}

/// What an element's `customData.slide` holds, a value of the wrong kind read as none.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub hidden: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transition: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<u64>,
}

impl Settings {
    pub fn of(element: &Element) -> Self {
        let data = element
            .get(CUSTOM_DATA)
            .and_then(|custom| custom.get(SLIDE_DATA))
            .and_then(Value::as_object);
        let field = |key: &str| data.and_then(|data| data.get(key));
        Self {
            notes: field(NOTES).and_then(Value::as_str).map(str::to_owned),
            hidden: field(HIDDEN).and_then(Value::as_bool) == Some(true),
            transition: field(TRANSITION)
                .and_then(Value::as_str)
                .and_then(|given| TRANSITIONS.into_iter().find(|known| *known == given)),
            step: field(STEP).and_then(step_value),
        }
    }
}

/// The frames of `list` as slides, in the order Present shows them: frames whose name starts with
/// a number first, by that number, then the rest, each run top to bottom and then left to right.
/// A frame whose id an earlier element holds is left out, as restore renames it.
pub fn slides_of(list: &[Element]) -> Vec<Slide<'_>> {
    let mut seen = HashSet::new();
    let mut slides = Vec::new();
    for element in list {
        if !seen.insert(element.get("id").map(Value::to_string)) {
            continue;
        }
        if element.is_deleted() || !is_frame(element) || element.str("id").is_none() {
            continue;
        }
        slides.push(Slide {
            frame: element,
            bounds: box_of(element),
            number: element.str("name").and_then(leading_number),
            settings: Settings::of(element),
        });
    }
    let rank = |slide: &Slide| (slide.number.is_none(), slide.number);
    let by = |a: f64, b: f64| a.partial_cmp(&b).unwrap_or(Ordering::Equal);
    slides.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then_with(|| by(a.bounds[1], b.bounds[1]))
            .then_with(|| by(a.bounds[0], b.bounds[0]))
    });
    slides
}

/// The elements `slide`'s picture shows: its frame, the shapes the frame holds, the shapes no
/// frame holds whose turned area overlaps it, and the labels bound to any of those.
pub fn shown_on<'a>(list: &'a [Element], slide: &Slide<'_>) -> Vec<&'a Element> {
    let id = slide.frame.id();
    let shown: HashSet<&str> = list
        .iter()
        .filter(|element| !element.is_deleted())
        .filter(|element| {
            element.str("id") == Some(id) || overlaps(turned_box(element), slide.bounds)
        })
        .filter(|element| {
            let framed = element.get(FRAME_ID).is_some_and(truthy);
            element.str("id") == Some(id)
                || element.str(FRAME_ID) == Some(id)
                || (!framed
                    && !element.get("containerId").is_some_and(truthy)
                    && !is_frame(element))
        })
        .filter_map(|element| element.str("id"))
        .collect();
    list.iter()
        .filter(|element| {
            !element.is_deleted()
                && (element.str("id").is_some_and(|id| shown.contains(id))
                    || element
                        .container_id()
                        .is_some_and(|container| shown.contains(container)))
        })
        .collect()
}

/// The first element holding each id, which keeps it when restore renames the rest.
pub fn first_by_id(list: &[Element]) -> HashMap<&str, &Element> {
    let mut by_id = HashMap::new();
    for element in list {
        if let Some(id) = element.str("id") {
            by_id.entry(id).or_insert(element);
        }
    }
    by_id
}

/// The step from which `element` shows: its container's for a label, else its own, 0 for none.
/// An arrow goes by its own step alone, whatever the shapes it is bound to wait for.
pub fn shown_from(element: &Element, by_id: &HashMap<&str, &Element>) -> u64 {
    let owner = element
        .container_id()
        .and_then(|container| by_id.get(container).copied())
        .unwrap_or(element);
    Settings::of(owner).step.unwrap_or_default()
}

pub fn is_frame(element: &Element) -> bool {
    matches!(element.kind(), FRAME | MAGIC_FRAME)
}

/// Whether `kind` elements take the slide setting `key` given as `value`, and the value is of its
/// kind or `null`, which removes it.
pub fn check_setting(kind: &str, key: &str, value: &Value) -> Result<(), String> {
    if FRAME_SETTINGS.contains(&key) && !matches!(kind, FRAME | MAGIC_FRAME) {
        return Err(format!("{key} {NOT_A_FRAME}"));
    }
    if let Some(size) = value
        .as_str()
        .map(str::len)
        .filter(|size| *size > MAX_TEXT_BYTES)
    {
        return Err(format!(
            "{key} is {size} bytes, over the {MAX_TEXT_BYTES}-byte limit"
        ));
    }
    let (valid, problem) = match key {
        NOTES => (value.is_string(), BAD_NOTES),
        HIDDEN => (value.is_boolean(), BAD_HIDDEN),
        TRANSITION => (
            value
                .as_str()
                .is_some_and(|given| TRANSITIONS.contains(&given)),
            BAD_TRANSITION,
        ),
        _ => (step_value(value).is_some(), BAD_STEP),
    };
    match valid || value.is_null() {
        true => Ok(()),
        false => Err(problem.to_owned()),
    }
}

/// Whether the `customData` an element holds can take slide settings: none, or an object.
pub fn check_custom_data(custom: Option<&Value>) -> Result<(), String> {
    match custom.is_none_or(|custom| custom.is_null() || custom.is_object()) {
        true => Ok(()),
        false => Err(BAD_CUSTOM_DATA.to_owned()),
    }
}

/// Sets the checked slide setting `key` in the element `fields`' `customData.slide`, or with
/// `null` removes it, then drops `slide` and `customData` once they hold nothing.
pub fn set_setting(fields: &mut Map<String, Value>, key: &str, value: &Value) {
    let mut custom = fields
        .get(CUSTOM_DATA)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut slide = custom
        .get(SLIDE_DATA)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    match value.is_null() {
        true => slide.remove(key),
        false => slide.insert(key.to_owned(), value.clone()),
    };
    match slide.is_empty() {
        true => custom.remove(SLIDE_DATA),
        false => custom.insert(SLIDE_DATA.to_owned(), Value::Object(slide)),
    };
    match custom.is_empty() {
        true => fields.remove(CUSTOM_DATA),
        false => fields.insert(CUSTOM_DATA.to_owned(), Value::Object(custom)),
    };
}

/// The number a frame's name starts with, after any blank space.
pub fn leading_number(name: &str) -> Option<u64> {
    let name = name.trim_start();
    let digits = name
        .find(|character: char| !character.is_ascii_digit())
        .map_or(name, |end| &name[..end]);
    (!digits.is_empty()).then(|| digits.parse().unwrap_or(u64::MAX))
}

/// The area restore gives `element`, as `[left, top, right, bottom]`: sizes made positive, a
/// sticky note grown to its least size, and a path measured from its points, made up from its
/// size when it holds fewer than two.
pub fn box_of(element: &Element) -> Bounds {
    let kind = element.kind();
    let (x, y) = (element.x(), element.y());
    if PATHS.contains(&kind) {
        let held = element.points();
        let points = match held.len() < 2 && kind != FREEDRAW {
            true => vec![[0.0, 0.0], [element.width(), element.height()]],
            false => held,
        };
        return points
            .iter()
            .map(|&[px, py]| [px, py, px, py])
            .reduce(|a, b| {
                [
                    a[0].min(b[0]),
                    a[1].min(b[1]),
                    a[2].max(b[2]),
                    a[3].max(b[3]),
                ]
            })
            .map_or([x, y, x, y], |[left, top, right, bottom]| {
                let (shifted_left, shifted_top) = (x + left, y + top);
                [
                    shifted_left,
                    shifted_top,
                    shifted_left + (right - left),
                    shifted_top + (bottom - top),
                ]
            });
    }
    let (width, height) = (element.width(), element.height());
    let (left, top) = (x.min(x + width), y.min(y + height));
    let (mut width, mut height) = (width.abs(), height.abs());
    if kind == STICKY_NOTE {
        let declared = ["baseHeight", "maxHeight", "height"]
            .into_iter()
            .find_map(|key| element.get(key).filter(|value| !value.is_null()))
            .and_then(Value::as_f64)
            .unwrap_or_default();
        let base_height = [declared, height, STICKY_NOTE_SIZE]
            .into_iter()
            .find(|value| *value != 0.0 && !value.is_nan())
            .unwrap_or_default()
            .max(STICKY_NOTE_MIN_SIZE);
        width = width.max(STICKY_NOTE_MIN_SIZE);
        height = height.max(base_height);
    }
    [left, top, left + width, top + height]
}

/// The upright area that holds `element`'s box turned by its angle about the box's centre.
pub fn turned_box(element: &Element) -> Bounds {
    let bounds = box_of(element);
    let angle = element.angle();
    if angle == 0.0 {
        return bounds;
    }
    let (box_width, box_height) = (bounds[2] - bounds[0], bounds[3] - bounds[1]);
    let (cos, sin) = (angle.cos().abs(), angle.sin().abs());
    let width = box_width * cos + box_height * sin;
    let height = box_width * sin + box_height * cos;
    let left = bounds[0] + (box_width - width) / 2.0;
    let top = bounds[1] + (box_height - height) / 2.0;
    [left, top, left + width, top + height]
}

/// Whether two areas overlap or touch.
pub fn overlaps(a: Bounds, b: Bounds) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

fn step_value(value: &Value) -> Option<u64> {
    value
        .as_f64()
        .filter(|step| step.fract() == 0.0 && *step >= 1.0)
        .map(|step| step as u64)
}

fn is_false(flag: &bool) -> bool {
    !flag
}

/// JavaScript's truthiness of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    /// The cases the web client's slide rules check too.
    const SHARED_CASES: &str = include_str!("testdata/slides-cases.json");

    #[derive(Deserialize)]
    struct Case {
        name: String,
        elements: Vec<Map<String, Value>>,
        slides: Vec<Expected>,
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct Expected {
        id: String,
        notes: Option<String>,
        steps: u64,
        hidden: bool,
        transition: Option<String>,
        shown: Vec<Vec<String>>,
    }

    #[test]
    fn slides_read_as_the_web_client_reads_them() {
        let cases: Vec<Case> = serde_json::from_str(SHARED_CASES).unwrap();
        for case in cases {
            let list: Vec<Element> = case.elements.into_iter().map(Element::from_map).collect();
            let by_id = first_by_id(&list);
            let read: Vec<Expected> = slides_of(&list)
                .iter()
                .map(|slide| {
                    let shown = shown_on(&list, slide);
                    let steps = shown
                        .iter()
                        .map(|element| shown_from(element, &by_id))
                        .max()
                        .unwrap_or_default();
                    Expected {
                        id: slide.frame.id().to_owned(),
                        notes: slide.settings.notes.clone(),
                        steps,
                        hidden: slide.settings.hidden,
                        transition: slide.settings.transition.map(str::to_owned),
                        shown: (0..=steps)
                            .map(|step| {
                                shown
                                    .iter()
                                    .filter(|element| shown_from(element, &by_id) <= step)
                                    .map(|element| element.id().to_owned())
                                    .collect()
                            })
                            .collect(),
                    }
                })
                .collect();
            assert_eq!(read, case.slides, "{}", case.name);
        }
    }

    #[test_case(" 12. Goals" => Some(12); "number_after_space")]
    #[test_case("Goals 2" => None; "number_after_the_title")]
    #[test_case("99999999999999999999999 Far" => Some(u64::MAX); "past_the_largest")]
    fn frame_names_lead_with_their_number(name: &str) -> Option<u64> {
        leading_number(name)
    }

    #[test_case("rectangle", NOTES, json!("Say hi") => matches Err(_); "notes_on_a_shape")]
    #[test_case("frame", NOTES, json!(3) => Err(BAD_NOTES.to_owned()); "notes_not_text")]
    #[test_case("frame", TRANSITION, json!("spin") => Err(BAD_TRANSITION.to_owned()); "unknown_transition")]
    #[test_case("rectangle", STEP, json!(0) => Err(BAD_STEP.to_owned()); "step_zero")]
    #[test_case("rectangle", STEP, json!(1.5) => Err(BAD_STEP.to_owned()); "step_fraction")]
    #[test_case("magicframe", HIDDEN, json!(true) => Ok(()); "hidden_frame")]
    #[test_case("frame", TRANSITION, Value::Null => Ok(()); "removed")]
    fn slide_settings_are_checked(kind: &str, key: &str, value: Value) -> Result<(), String> {
        check_setting(kind, key, &value)
    }

    #[test]
    fn removing_the_last_setting_drops_what_held_it() {
        let mut fields = Map::new();
        set_setting(&mut fields, STEP, &json!(2));
        assert_eq!(
            Value::Object(fields.clone()),
            json!({ "customData": { "slide": { "step": 2 } } })
        );
        set_setting(&mut fields, STEP, &Value::Null);
        assert_eq!(fields, Map::new());
    }

    #[test]
    fn settings_keep_the_custom_data_beside_them() {
        let mut fields = json!({ "customData": { "owner": "me" } })
            .as_object()
            .cloned()
            .unwrap();
        set_setting(&mut fields, NOTES, &json!("Hi"));
        set_setting(&mut fields, NOTES, &Value::Null);
        assert_eq!(
            Value::Object(fields),
            json!({ "customData": { "owner": "me" } })
        );
    }
}
