//! A drawing's frames as the slides of a deck, in the order the web UI's Present shows them, and
//! the slide settings an element keeps in its `customData.slide`: a frame's `notes`, `hidden` and
//! `transition`, and any other element's `step`. The web client's `slides.ts` holds the same rules,
//! and `testdata/slides-cases.json` holds the cases both check.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::{Map, Value};

use super::MAX_TEXT_BYTES;
use super::element::{ARROW, Element, End, FRAME, FRAME_ID, LINE, MAGIC_FRAME, STICKY_NOTE};
use super::geometry::Bounds;

pub const NOTES: &str = "notes";
pub const HIDDEN: &str = "hidden";
pub const TRANSITION: &str = "transition";
pub const STEP: &str = "step";
pub const SETTINGS: [&str; 4] = [NOTES, HIDDEN, TRANSITION, STEP];
/// The settings only a frame takes.
const FRAME_SETTINGS: [&str; 3] = [NOTES, HIDDEN, TRANSITION];
pub const TRANSITIONS: [&str; 4] = ["fade", "slide", "zoom", "none"];
/// The highest slide number: a name that starts with a higher one is unnumbered.
pub const MAX_SLIDE_NUMBER: u64 = 9999;
/// The highest step an element may wait for: a write refuses a higher one, and a read takes it
/// as none.
pub const MAX_STEP: u64 = 99;
/// What may follow a frame name's number, besides whitespace, for it to number the slide, as in
/// `2. Goals`, `1.2 Details` or `3 - Plan`.
pub const NUMBER_SEPARATORS: [char; 6] = ['.', ')', ':', '-', '–', '—'];
const CUSTOM_DATA: &str = "customData";
const SLIDE_DATA: &str = "slide";
const CONTAINER_ID: &str = "containerId";
const LEGACY_LINE: &str = "draw";
const FREEDRAW: &str = "freedraw";
const PATHS: [&str; 4] = [LINE, LEGACY_LINE, ARROW, FREEDRAW];
/// A sticky note is at least this wide and tall, and this tall when nothing sets its height.
const STICKY_NOTE_MIN_SIZE: f64 = 75.0;
const STICKY_NOTE_SIZE: f64 = 250.0;
/// JavaScript's `\s` lacks this one of Unicode's white space and adds the byte order mark.
const NEXT_LINE: char = '\u{85}';
const BYTE_ORDER_MARK: char = '\u{feff}';
pub const NOT_A_FRAME: &str = "is a slide setting only frames take";
pub const STEP_ON_A_FRAME: &str =
    "a frame shows from the start of its slide, so it takes no step; set step on what it holds";
pub const STEP_ON_A_LABEL: &str = "a label shows with its shape; set step on the label's shape";
pub const BAD_NOTES: &str = "notes must be a string, or null to remove them";
pub const BAD_HIDDEN: &str = "hidden must be true or false, or null to remove it";
pub const BAD_TRANSITION: &str =
    "transition must be \"fade\", \"slide\", \"zoom\" or \"none\", or null to remove it";
pub const BAD_STEP: &str = "step must be a whole number from 1 to 99, or null to remove it";
pub const BAD_CUSTOM_DATA: &str = "customData must be an object to hold slide settings";
pub const BAD_SLIDE_DATA: &str =
    "customData.slide must be an object of slide settings; give it one or null to clear it";

/// One frame of a drawing shown as a slide.
#[derive(Clone, Debug)]
pub struct Slide<'a> {
    pub frame: &'a Element,
    pub bounds: Bounds,
    /// The number the frame's name starts with, as in `1 Intro` or `2. Goals`.
    pub number: Option<u64>,
    pub settings: Settings,
}

/// What an element's `customData.slide` holds, a value of the wrong kind read as none. Notes are
/// whole: a write bounds them.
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
            step: step_of(element),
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
        if gone(element) || !is_frame(element) || element.str("id").is_none() {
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

/// Each element's [`turned_box`], in the order of `list`.
pub fn turned_boxes(list: &[Element]) -> Vec<Bounds> {
    list.iter().map(turned_box).collect()
}

/// The elements `slide`'s picture shows: its frame, the shapes the frame holds, the shapes no
/// frame holds whose turned area, in `boxes`, overlaps it, and the labels bound to any of those.
pub fn shown_on<'a>(list: &'a [Element], boxes: &[Bounds], slide: &Slide<'_>) -> Vec<&'a Element> {
    let id = slide.frame.id();
    let shown: HashSet<&str> = list
        .iter()
        .zip(boxes)
        .filter(|(element, bounds)| {
            !gone(element) && (element.str("id") == Some(id) || overlaps(**bounds, slide.bounds))
        })
        .map(|(element, _)| element)
        .filter(|element| {
            let framed = element.get(FRAME_ID).is_some_and(truthy);
            element.str("id") == Some(id)
                || element.str(FRAME_ID) == Some(id)
                || (!framed && !element.get(CONTAINER_ID).is_some_and(truthy) && !is_frame(element))
        })
        .filter_map(|element| element.str("id"))
        .collect();
    list.iter()
        .filter(|element| {
            !gone(element)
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

/// The step from which `element` shows, 0 for none: its container's for a label, else its own,
/// and for an arrow without one, the latest of the elements its ends are bound to, so it never
/// points at nothing.
pub fn shown_from(element: &Element, by_id: &HashMap<&str, &Element>) -> u64 {
    let owner = owner_of(element, by_id);
    if let Some(step) = step_of(owner) {
        return step;
    }
    if owner.kind() != ARROW {
        return 0;
    }
    End::BOTH
        .into_iter()
        .filter_map(|end| owner.get(end.binding_key())?.get("elementId")?.as_str())
        .filter_map(|id| by_id.get(id).copied())
        .filter(|bound| !gone(bound))
        .filter_map(|bound| step_of(owner_of(bound, by_id)))
        .max()
        .unwrap_or_default()
}

/// Whether the drawing leaves `element` out, as JavaScript reads a truthy `isDeleted`.
pub fn gone(element: &Element) -> bool {
    element.get("isDeleted").is_some_and(truthy)
}

pub fn is_frame(element: &Element) -> bool {
    matches!(element.kind(), FRAME | MAGIC_FRAME)
}

/// Applies `given`'s `customData` and then its slide settings to the element `fields`, whatever
/// order `given` lists them in, a setting of `null` removing it, and checks the slide settings
/// the element ends up with. Refuses a `customData` or `customData.slide` of another kind than an
/// object when there are settings to keep in it.
pub fn apply_settings(
    fields: &mut Map<String, Value>,
    given: &Map<String, Value>,
) -> Result<(), String> {
    let settings: Vec<(&str, &Value)> = SETTINGS
        .into_iter()
        .filter_map(|key| Some((key, given.get(key)?)))
        .collect();
    let custom = given.get(CUSTOM_DATA);
    if custom.is_none() && settings.is_empty() {
        return Ok(());
    }
    if let Some(custom) = custom {
        fields.insert(CUSTOM_DATA.to_owned(), custom.clone());
    }
    let held = fields.get(CUSTOM_DATA);
    if !settings.is_empty() && !held.is_none_or(|held| held.is_null() || held.is_object()) {
        return Err(BAD_CUSTOM_DATA.to_owned());
    }
    if held
        .and_then(|held| held.get(SLIDE_DATA))
        .is_some_and(|slide| !slide.is_null() && !slide.is_object())
    {
        return Err(BAD_SLIDE_DATA.to_owned());
    }
    for (key, value) in settings {
        set_setting(fields, key, value);
    }
    let kind = fields
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let label = fields.get(CONTAINER_ID).is_some_and(truthy);
    let slide = fields
        .get(CUSTOM_DATA)
        .and_then(|custom| custom.get(SLIDE_DATA))
        .and_then(Value::as_object);
    for (key, value) in SETTINGS
        .into_iter()
        .filter_map(|key| Some((key, slide?.get(key)?)))
    {
        check_setting(kind, label, key, value)?;
    }
    Ok(())
}

/// Whether a `kind` element, a label when `label`, takes the slide setting `key` given as `value`,
/// and the value is of its kind. `null`, which removes a setting, always passes.
pub fn check_setting(kind: &str, label: bool, key: &str, value: &Value) -> Result<(), String> {
    if value.is_null() {
        return Ok(());
    }
    let frame = matches!(kind, FRAME | MAGIC_FRAME);
    if FRAME_SETTINGS.contains(&key) && !frame {
        return Err(format!("{key} {NOT_A_FRAME}"));
    }
    if key == STEP && frame {
        return Err(STEP_ON_A_FRAME.to_owned());
    }
    if key == STEP && label {
        return Err(STEP_ON_A_LABEL.to_owned());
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
    match valid {
        true => Ok(()),
        false => Err(problem.to_owned()),
    }
}

/// Sets the slide setting `key` in the element `fields`' `customData.slide`, or with `null`
/// removes it, then drops `slide` and `customData` once they hold nothing.
fn set_setting(fields: &mut Map<String, Value>, key: &str, value: &Value) {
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

/// The slide number a frame's name starts with, after any whitespace as JavaScript's `\s` reads
/// it, and what follows its digits. The digits number the slide when the name ends after them or
/// goes on with whitespace or one of [`NUMBER_SEPARATORS`], so `1.2 Details` is 1 and a leading
/// year, as in `2025 Roadmap`, numbers a slide, while `3D printing` and numbers past
/// [`MAX_SLIDE_NUMBER`] are none.
pub fn numbered(name: &str) -> Option<(u64, &str)> {
    let name = name.trim_start_matches(is_blank);
    let end = name
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(name.len());
    let (digits, rest) = name.split_at(end);
    let number = digits
        .parse()
        .ok()
        .filter(|number| *number <= MAX_SLIDE_NUMBER)?;
    rest.chars()
        .next()
        .is_none_or(|next| is_blank(next) || NUMBER_SEPARATORS.contains(&next))
        .then_some((number, rest))
}

pub fn leading_number(name: &str) -> Option<u64> {
    numbered(name).map(|(number, _)| number)
}

/// JavaScript's `\s`: Unicode's white space but [`NEXT_LINE`], and the [`BYTE_ORDER_MARK`].
pub fn is_blank(character: char) -> bool {
    character == BYTE_ORDER_MARK || (character != NEXT_LINE && character.is_whitespace())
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
        .filter(|step| step.fract() == 0.0 && (1.0..=MAX_STEP as f64).contains(step))
        .map(|step| step as u64)
}

/// The element's own step, from its `customData.slide`.
fn step_of(element: &Element) -> Option<u64> {
    element
        .get(CUSTOM_DATA)?
        .get(SLIDE_DATA)?
        .get(STEP)
        .and_then(step_value)
}

/// The element whose step `element` goes by: its container for a label, else itself.
fn owner_of<'a>(element: &'a Element, by_id: &HashMap<&str, &'a Element>) -> &'a Element {
    element
        .container_id()
        .and_then(|container| by_id.get(container).copied())
        .unwrap_or(element)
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
            let boxes = turned_boxes(&list);
            let read: Vec<Expected> = slides_of(&list)
                .iter()
                .map(|slide| {
                    let shown = shown_on(&list, &boxes, slide);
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

    #[test_case(" 12. Goals" => Some((12, ". Goals")); "number_after_space")]
    #[test_case("\u{feff}1 Intro" => Some((1, " Intro")); "after_a_byte_order_mark")]
    #[test_case("\u{85}1 Intro" => None; "after_a_next_line")]
    #[test_case("1.2 Details" => Some((1, ".2 Details")); "sub_numbered")]
    #[test_case("2025 Roadmap" => Some((2025, " Roadmap")); "a_leading_year")]
    #[test_case("7" => Some((7, "")); "number_alone")]
    #[test_case("3D printing" => None; "digits_in_a_word")]
    #[test_case("10000 Big" => None; "past_the_highest_number")]
    #[test_case("99999999999999999999999 Far" => None; "past_the_largest_integer")]
    #[test_case("Goals 2" => None; "number_after_the_title")]
    fn frame_names_lead_with_their_number(name: &str) -> Option<(u64, &str)> {
        numbered(name)
    }

    #[test_case("rectangle", false, NOTES, json!("Say hi") => Err(format!("{NOTES} {NOT_A_FRAME}")); "notes_on_a_shape")]
    #[test_case("frame", false, NOTES, json!(3) => Err(BAD_NOTES.to_owned()); "notes_not_text")]
    #[test_case("frame", false, TRANSITION, json!("spin") => Err(BAD_TRANSITION.to_owned()); "unknown_transition")]
    #[test_case("rectangle", false, STEP, json!(0) => Err(BAD_STEP.to_owned()); "step_zero")]
    #[test_case("rectangle", false, STEP, json!(1.5) => Err(BAD_STEP.to_owned()); "step_fraction")]
    #[test_case("rectangle", false, STEP, json!(MAX_STEP + 1) => Err(BAD_STEP.to_owned()); "step_past_the_highest")]
    #[test_case("rectangle", false, STEP, json!(MAX_STEP) => Ok(()); "the_highest_step")]
    #[test_case("frame", false, STEP, json!(1) => Err(STEP_ON_A_FRAME.to_owned()); "step_on_a_frame")]
    #[test_case("magicframe", false, STEP, json!(1) => Err(STEP_ON_A_FRAME.to_owned()); "step_on_a_magic_frame")]
    #[test_case("text", true, STEP, json!(1) => Err(STEP_ON_A_LABEL.to_owned()); "step_on_a_label")]
    #[test_case("text", true, STEP, Value::Null => Ok(()); "step_removed_from_a_label")]
    #[test_case("magicframe", false, HIDDEN, json!(true) => Ok(()); "hidden_frame")]
    #[test_case("frame", false, TRANSITION, Value::Null => Ok(()); "removed")]
    fn slide_settings_are_checked(
        kind: &str,
        label: bool,
        key: &str,
        value: Value,
    ) -> Result<(), String> {
        check_setting(kind, label, key, &value)
    }

    fn fields(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test_case(json!({ "type": "rectangle" }), json!({ "step": 2 }) => Ok(json!({ "type": "rectangle", "customData": { "slide": { "step": 2 } } })); "a_new_step")]
    #[test_case(json!({ "type": "rectangle", "customData": { "slide": { "step": 2 } } }), json!({ "step": null }) => Ok(json!({ "type": "rectangle" })); "the_last_setting_removed")]
    #[test_case(json!({ "type": "frame", "customData": { "owner": "me" } }), json!({ "notes": "Hi" }) => Ok(json!({ "type": "frame", "customData": { "owner": "me", "slide": { "notes": "Hi" } } })); "beside_other_custom_data")]
    #[test_case(json!({ "type": "rectangle", "customData": { "slide": "x" } }), json!({ "step": 2 }) => Err(BAD_SLIDE_DATA.to_owned()); "a_slide_that_is_not_an_object")]
    #[test_case(json!({ "type": "rectangle" }), json!({ "customData": { "slide": [] } }) => Err(BAD_SLIDE_DATA.to_owned()); "a_given_slide_that_is_not_an_object")]
    #[test_case(json!({ "type": "rectangle", "customData": "x" }), json!({ "step": 2 }) => Err(BAD_CUSTOM_DATA.to_owned()); "custom_data_that_is_not_an_object")]
    #[test_case(json!({ "type": "rectangle" }), json!({ "customData": { "slide": { "step": 0 } } }) => Err(BAD_STEP.to_owned()); "a_step_given_in_custom_data")]
    #[test_case(json!({ "type": "frame", "customData": { "slide": { "step": 1 } } }), json!({ "notes": "Hi" }) => Err(STEP_ON_A_FRAME.to_owned()); "what_the_element_ends_up_with")]
    fn settings_apply_over_custom_data(held: Value, given: Value) -> Result<Value, String> {
        let mut held = fields(held);
        apply_settings(&mut held, &fields(given)).map(|()| Value::Object(held))
    }
}
