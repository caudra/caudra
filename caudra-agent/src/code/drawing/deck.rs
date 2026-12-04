//! Slide decks from skeletons: a `slide` skeleton unfolds into a frame of the slide's size and the
//! elements it holds, given relative to its top left, and every skeleton's `notes`, `hidden`,
//! `transition` and `step` move into its `customData.slide`.

use std::borrow::Cow;
use std::ops::RangeInclusive;

use serde_json::{Map, Value};

use super::DrawingError;
use super::edit::{CAMERA_UPDATE, DELETE, RESTORE_CHECKPOINT};
use super::element::{Elements, FRAME, MAGIC_FRAME, TEXT, number, random_id};
use super::geometry::{Bounds, Point};
use super::skeleton::{Placed, kind_of, numbers};
use super::slides::{
    HIDDEN, MAX_SLIDE_NUMBER, NOTES, SETTINGS, TRANSITION, apply_settings, check_setting, is_blank,
    leading_number, overlaps, slides_of,
};

pub const SLIDE: &str = "slide";
const ELEMENTS: &str = "elements";
const NAME: &str = "name";
const CUSTOM_DATA: &str = "customData";
const LABEL: &str = "label";
const FONT_SIZE: &str = "fontSize";
/// A slide's size when its skeleton gives none: 16:9.
const SLIDE_WIDTH: f64 = 1920.0;
const SLIDE_HEIGHT: f64 = 1080.0;
/// The font size a slide's text and labels take when they give none, which reads on a slide
/// 1920 wide.
pub const SLIDE_FONT_SIZE: f64 = 32.0;
/// The space the grid of slides leaves between them.
const SLIDE_GAP: f64 = 200.0;
/// The slides one row of the grid holds before the next row starts below it.
const SLIDES_PER_ROW: usize = 4;
/// How many places of the grid a slide tries, from the first one the call's slides left, before it
/// goes below everything instead.
const MAX_SLOT_PROBES: usize = 64;
const SLIDE_FIELDS: [&str; 12] = [
    "type",
    "id",
    NAME,
    "x",
    "y",
    "width",
    "height",
    ELEMENTS,
    CUSTOM_DATA,
    NOTES,
    HIDDEN,
    TRANSITION,
];
/// What a slide's `elements` cannot hold.
const NOT_IN_A_SLIDE: [&str; 6] = [
    SLIDE,
    FRAME,
    MAGIC_FRAME,
    CAMERA_UPDATE,
    DELETE,
    RESTORE_CHECKPOINT,
];
pub const BOTH_OR_NEITHER: &str =
    "give a slide both x and y, or neither to place it after the others";
pub const NOT_A_LIST: &str = "elements must be a list of element skeletons";
pub const NOT_A_NAME: &str = "name must be a string";
pub const NOT_AN_OBJECT: &str = "is not an object";
pub const NOT_ABOVE_ZERO: &str = "must be above 0";
pub const NO_NUMBER_LEFT: &str =
    "the slides already reach number 9999; name this one with a number of its own";
pub const NO_ROOM: &str = "no place is left below the drawing; give the slide x and y";
pub const PAST_THE_LARGEST: &str = "is past the largest number once the slide's position is added";
pub const NOT_ON_A_SLIDE: &str = "a slide cannot hold a";

/// How many elements `skeleton` adds before labels: a slide's frame and the elements it holds,
/// else one.
pub fn count(skeleton: &Map<String, Value>) -> usize {
    match kind_of(skeleton) == SLIDE {
        true => {
            1 + skeleton
                .get(ELEMENTS)
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
        }
        false => 1,
    }
}

/// The skeletons with each `slide` unfolded into its frame and the elements it holds, and each
/// skeleton's slide settings moved into its `customData.slide`.
pub fn unfold<'s>(
    elements: &Elements,
    placed: Vec<Placed<'s>>,
) -> Result<Vec<Placed<'s>>, DrawingError> {
    let mut deck = Deck::of(elements, &placed);
    let mut unfolded = Vec::with_capacity(placed.len());
    for entry in placed {
        match kind_of(&entry.skeleton) == SLIDE {
            true => deck.unfold(&entry, &mut unfolded)?,
            false => unfolded.push(entry),
        }
    }
    unfolded.into_iter().map(settled).collect()
}

/// What placing and naming new slides needs: the highest slide number so far, the areas taken,
/// and the first place of the grid no slide of the call took.
struct Deck {
    highest: u64,
    origin: Point,
    taken: Vec<Bounds>,
    bottom: f64,
    next_slot: usize,
}

impl Deck {
    /// The deck of the drawing's `elements`, with the areas the skeletons `placed` give, a slide's
    /// and what it holds among them, taken from the start.
    fn of(elements: &Elements, placed: &[Placed<'_>]) -> Self {
        let slides = slides_of(elements.list());
        let names = placed
            .iter()
            .filter(|entry| matches!(kind_of(&entry.skeleton), SLIDE | FRAME | MAGIC_FRAME))
            .filter_map(|entry| entry.skeleton.get(NAME)?.as_str());
        let origin = slides
            .first()
            .map_or([0.0, 0.0], |slide| [slide.bounds[0], slide.bounds[1]]);
        let mut deck = Self {
            highest: slides
                .iter()
                .filter_map(|slide| slide.number)
                .chain(names.filter_map(leading_number))
                .max()
                .unwrap_or_default(),
            origin,
            taken: Vec::new(),
            bottom: origin[1],
            next_slot: 0,
        };
        for element in elements
            .list()
            .iter()
            .filter(|element| !element.is_deleted())
        {
            deck.take(element.bounds());
        }
        for entry in placed {
            let skeleton = entry.skeleton.as_ref();
            if kind_of(skeleton) != SLIDE {
                deck.take_area(skeleton, None);
                continue;
            }
            let (Some(x), Some(y)) = (given(skeleton, "x"), given(skeleton, "y")) else {
                continue;
            };
            let size = |key: &str, default: f64| {
                given(skeleton, key)
                    .filter(|size| *size > 0.0)
                    .unwrap_or(default)
            };
            deck.take([
                x,
                y,
                x + size("width", SLIDE_WIDTH),
                y + size("height", SLIDE_HEIGHT),
            ]);
            deck.take_held(skeleton, [x, y]);
        }
        deck
    }

    fn take(&mut self, bounds: Bounds) {
        if bounds.iter().all(|edge| edge.is_finite()) {
            self.bottom = self.bottom.max(bounds[3]);
            self.taken.push(bounds);
        }
    }

    /// Takes the area `skeleton` gives, counted from `origin` when a slide there holds it.
    fn take_area(&mut self, skeleton: &Map<String, Value>, origin: Option<Point>) {
        let at = |key: &str, offset: Option<f64>| match offset {
            Some(offset) => Some(given(skeleton, key).unwrap_or_default() + offset),
            None => given(skeleton, key),
        };
        let (Some(x), Some(y)) = (
            at("x", origin.map(|[x, _]| x)),
            at("y", origin.map(|[_, y]| y)),
        ) else {
            return;
        };
        let (width, height) = (
            given(skeleton, "width").unwrap_or_default(),
            given(skeleton, "height").unwrap_or_default(),
        );
        self.take([
            x.min(x + width),
            y.min(y + height),
            x.max(x + width),
            y.max(y + height),
        ]);
    }

    /// Takes the areas of what the slide `skeleton` at `origin` holds.
    fn take_held(&mut self, skeleton: &Map<String, Value>, origin: Point) {
        for held in skeleton
            .get(ELEMENTS)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
        {
            self.take_area(held, Some(origin));
        }
    }

    /// Adds the frame `entry` describes and then the elements it holds to `into`.
    fn unfold<'s>(
        &mut self,
        entry: &Placed<'_>,
        into: &mut Vec<Placed<'s>>,
    ) -> Result<(), DrawingError> {
        let skeleton = entry.skeleton.as_ref();
        if let Some(field) = skeleton
            .keys()
            .find(|field| !SLIDE_FIELDS.contains(&field.as_str()))
        {
            return Err(entry.refused(format!(
                "a slide takes only {}, not {field}",
                SLIDE_FIELDS.join(", ")
            )));
        }
        numbers(skeleton).map_err(|problem| entry.refused(problem))?;
        let size = |key: &str, default: f64| match given(skeleton, key) {
            None => Ok(default),
            Some(size) if size > 0.0 => Ok(size),
            Some(_) => Err(entry.refused(format!("{key} {NOT_ABOVE_ZERO}"))),
        };
        let (width, height) = (size("width", SLIDE_WIDTH)?, size("height", SLIDE_HEIGHT)?);
        let ([x, y], placed) = match (given(skeleton, "x"), given(skeleton, "y")) {
            (Some(x), Some(y)) => ([x, y], false),
            (None, None) => (self.free_place(width, height), true),
            _ => return Err(entry.refused(BOTH_OR_NEITHER)),
        };
        let area = [x, y, x + width, y + height];
        if !area.iter().all(|edge| edge.is_finite()) {
            return Err(entry.refused(NO_ROOM));
        }
        if placed {
            self.take(area);
            self.take_held(skeleton, [x, y]);
        }
        let mut frame = skeleton.clone();
        frame.remove(ELEMENTS);
        frame.insert("type".to_owned(), Value::from(FRAME));
        frame.insert(NAME.to_owned(), Value::from(self.named(entry)?));
        for (key, value) in [("x", x), ("y", y), ("width", width), ("height", height)] {
            frame.insert(key.to_owned(), number(value));
        }
        if !frame.get("id").is_some_and(|id| !id.is_null()) {
            frame.insert("id".to_owned(), Value::from(random_id()));
        }
        let held = match skeleton.get(ELEMENTS) {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(held)) => held.clone(),
            Some(_) => return Err(entry.refused(NOT_A_LIST)),
        };
        let mut children = Vec::with_capacity(held.len());
        let mut nested = Vec::with_capacity(held.len());
        for (index, element) in held.into_iter().enumerate() {
            let path = format!("{}.{ELEMENTS}[{index}]", entry.path);
            let Value::Object(mut element) = element else {
                return Err(DrawingError::Skeleton(format!("{path} {NOT_AN_OBJECT}")));
            };
            let kind = kind_of(&element);
            if NOT_IN_A_SLIDE.contains(&kind) {
                return Err(DrawingError::Skeleton(format!(
                    "{path}: {NOT_ON_A_SLIDE} {kind}; add it beside the slide"
                )));
            }
            if kind == TEXT {
                readable(&mut element);
            }
            if let Some(Value::Object(label)) = element.get_mut(LABEL) {
                readable(label);
            }
            shift(&mut element, [x, y], true).map_err(|axis| past_the_largest(&path, axis))?;
            for end in ["start", "end"] {
                if let Some(Value::Object(bound)) = element.get_mut(end) {
                    shift(bound, [x, y], false)
                        .map_err(|axis| past_the_largest(&format!("{path}.{end}"), axis))?;
                }
            }
            if element.get("id").is_none_or(Value::is_null) {
                element.insert("id".to_owned(), Value::from(random_id()));
            }
            children.extend(element.get("id").cloned());
            nested.push(Placed::new(path, Cow::Owned(element)));
        }
        frame.insert("children".to_owned(), Value::Array(children));
        into.push(Placed::new(entry.path.clone(), Cow::Owned(frame)));
        into.extend(nested);
        Ok(())
    }

    /// The slide's name: the one given when it starts with a number, else the next number before
    /// the name given, or the number alone.
    fn named(&mut self, entry: &Placed<'_>) -> Result<String, DrawingError> {
        let name = match entry.skeleton.get(NAME) {
            None | Some(Value::Null) => "",
            Some(Value::String(name)) => name.trim_matches(is_blank),
            Some(_) => return Err(entry.refused(NOT_A_NAME)),
        };
        if leading_number(name).is_some() {
            return Ok(name.to_owned());
        }
        self.highest = self
            .highest
            .checked_add(1)
            .filter(|number| *number <= MAX_SLIDE_NUMBER)
            .ok_or_else(|| entry.refused(NO_NUMBER_LEFT))?;
        Ok(match name.is_empty() {
            true => self.highest.to_string(),
            false => format!("{} {name}", self.highest),
        })
    }

    /// The first place of the grid, rows of [`SLIDES_PER_ROW`] from the first slide's top left,
    /// from the one after the last this call took, where a slide this big overlaps nothing, or
    /// below everything when none of [`MAX_SLOT_PROBES`] is free.
    fn free_place(&mut self, width: f64, height: f64) -> Point {
        let [left, top] = self.origin;
        let pitch = [width + SLIDE_GAP, height + SLIDE_GAP];
        let first = self.next_slot;
        let slot_at = |slot: usize| {
            [
                left + (slot % SLIDES_PER_ROW) as f64 * pitch[0],
                top + (slot / SLIDES_PER_ROW) as f64 * pitch[1],
            ]
        };
        let rows = [
            first / SLIDES_PER_ROW,
            (first + MAX_SLOT_PROBES - 1) / SLIDES_PER_ROW,
        ];
        let mut blocked = [false; MAX_SLOT_PROBES];
        for &taken in &self.taken {
            let columns = cells(
                [taken[0], taken[2]],
                [left, pitch[0], width],
                [0, SLIDES_PER_ROW - 1],
            );
            for row in cells([taken[1], taken[3]], [top, pitch[1], height], rows) {
                for column in columns.clone() {
                    let slot = row * SLIDES_PER_ROW + column;
                    let [x, y] = slot_at(slot);
                    if (first..first + MAX_SLOT_PROBES).contains(&slot)
                        && overlaps([x, y, x + width, y + height], taken)
                    {
                        blocked[slot - first] = true;
                    }
                }
            }
        }
        match (first..first + MAX_SLOT_PROBES).find(|slot| !blocked[slot - first]) {
            Some(slot) => {
                self.next_slot = slot + 1;
                slot_at(slot)
            }
            None => [left, self.bottom + SLIDE_GAP],
        }
    }
}

/// Along one axis, the cells from `limits` whose slot, of `size` every `pitch` from `start`, may
/// touch `span`, one more each side for rounding.
fn cells(
    [near, far]: [f64; 2],
    [start, pitch, size]: [f64; 3],
    [low, high]: [usize; 2],
) -> RangeInclusive<usize> {
    let from = ((near - size - start) / pitch).floor() - 1.0;
    let to = ((far - start) / pitch).ceil() + 1.0;
    (from.max(low as f64) as usize)..=(to.min(high as f64).max(0.0) as usize)
}

/// Gives a text, or a label, no font size of its own the one a slide reads at.
fn readable(fields: &mut Map<String, Value>) {
    if fields.get(FONT_SIZE).is_none_or(Value::is_null) {
        fields.insert(FONT_SIZE.to_owned(), number(SLIDE_FONT_SIZE));
    }
}

fn given(skeleton: &Map<String, Value>, key: &str) -> Option<f64> {
    skeleton.get(key).and_then(Value::as_f64)
}

fn past_the_largest(path: &str, axis: &str) -> DrawingError {
    DrawingError::Skeleton(format!("{path}.{axis} {PAST_THE_LARGEST}"))
}

/// Moves a skeleton given relative to a slide's top left by `by`. With `placed`, a skeleton
/// without `x` or `y` takes the slide's. Refuses with the axis that moves past the largest number.
fn shift(skeleton: &mut Map<String, Value>, by: Point, placed: bool) -> Result<(), &'static str> {
    for (key, offset) in ["x", "y"].into_iter().zip(by) {
        let moved = match skeleton.get(key) {
            None | Some(Value::Null) => placed.then_some(offset),
            Some(value) => value.as_f64().map(|value| value + offset),
        };
        if let Some(moved) = moved {
            if !moved.is_finite() {
                return Err(key);
            }
            skeleton.insert(key.to_owned(), number(moved));
        }
    }
    Ok(())
}

/// The skeleton with its slide settings moved into its `customData.slide`, beside any
/// `customData` it gives, and checked there. A label takes no slide settings.
fn settled(entry: Placed<'_>) -> Result<Placed<'_>, DrawingError> {
    let skeleton = entry.skeleton.as_ref();
    if let Some(label) = skeleton.get(LABEL).and_then(Value::as_object) {
        for (key, value) in SETTINGS
            .into_iter()
            .filter_map(|key| Some((key, label.get(key)?)))
        {
            check_setting(TEXT, true, key, value)
                .map_err(|problem| entry.refused(format!("{LABEL}: {problem}")))?;
        }
    }
    let holds_slide = skeleton
        .get(CUSTOM_DATA)
        .and_then(|custom| custom.get(SLIDE))
        .is_some();
    if !holds_slide && !SETTINGS.iter().any(|key| skeleton.contains_key(*key)) {
        return Ok(entry);
    }
    let mut fields = skeleton.clone();
    let mut given: Map<String, Value> = SETTINGS
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), fields.remove(key)?)))
        .collect();
    if let Some(custom) = fields.get(CUSTOM_DATA) {
        given.insert(CUSTOM_DATA.to_owned(), custom.clone());
    }
    apply_settings(&mut fields, &given).map_err(|problem| entry.refused(problem))?;
    Ok(Placed::new(entry.path, Cow::Owned(fields)))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::super::MAX_SKELETONS;
    use super::super::edit::create;
    use super::super::element::{Element, End, FRAME_ID};
    use super::super::scene::Scene;
    use super::super::slides::{BAD_TRANSITION, STEP_ON_A_LABEL};
    use super::*;

    const SLOT_WIDTH: f64 = SLIDE_WIDTH + SLIDE_GAP;
    const FAR: f64 = 1e308;

    fn drawing(elements: Value) -> Scene {
        let elements = elements.as_array().cloned().unwrap_or_default();
        create(&elements, None).expect("the drawing is created").0
    }

    fn element<'a>(scene: &'a Scene, id: &str) -> &'a Element {
        scene.elements().get(id).expect("the element exists")
    }

    fn frame(scene: &Scene, id: &str) -> (Option<String>, Bounds) {
        let frame = element(scene, id);
        (
            frame.str(NAME).map(str::to_owned),
            [frame.x(), frame.y(), frame.width(), frame.height()],
        )
    }

    fn full(x: f64) -> Bounds {
        [x, 0.0, SLIDE_WIDTH, SLIDE_HEIGHT]
    }

    #[test]
    fn slides_take_the_next_numbers_and_free_places() {
        let mut scene = drawing(json!([
            { "type": "slide", "id": "s1", "name": "1 Intro", "elements": [{ "type": "rectangle", "id": "a", "x": 10, "y": 20 }] },
        ]));
        scene
            .add(&[
                json!({ "type": "slide", "id": "s2", "name": "Goals", "elements": [{ "type": "rectangle", "id": "b", "x": 10, "y": 20, "step": 2 }] }),
                json!({ "type": "slide", "id": "s3", "hidden": true }),
                json!({ "type": "slide", "id": "s4", "name": "3D printing" }),
            ])
            .expect("the slides are added");
        assert_eq!(frame(&scene, "s1"), (Some("1 Intro".to_owned()), full(0.0)));
        assert_eq!(
            frame(&scene, "s2"),
            (Some("2 Goals".to_owned()), full(SLOT_WIDTH))
        );
        assert_eq!(
            frame(&scene, "s3"),
            (Some("3".to_owned()), full(2.0 * SLOT_WIDTH))
        );
        assert_eq!(
            frame(&scene, "s4"),
            (Some("4 3D printing".to_owned()), full(3.0 * SLOT_WIDTH))
        );
        let held = element(&scene, "b");
        assert_eq!(
            (held.x(), held.y(), held.str(FRAME_ID)),
            (SLOT_WIDTH + 10.0, 20.0, Some("s2"))
        );
        assert_eq!(
            held.get(CUSTOM_DATA),
            Some(&json!({ "slide": { "step": 2 } }))
        );
        assert_eq!(
            element(&scene, "s3").get(CUSTOM_DATA),
            Some(&json!({ "slide": { "hidden": true } }))
        );
    }

    #[test]
    fn a_slide_goes_clear_of_what_the_drawing_holds() {
        let mut scene = drawing(json!([
            { "type": "rectangle", "x": 0, "y": 0, "width": 300, "height": 300 },
        ]));
        scene
            .add(&[json!({ "type": "slide", "id": "s" })])
            .expect("the slide is added");
        assert_eq!(frame(&scene, "s").1[0], SLOT_WIDTH);
    }

    #[test]
    fn a_slide_goes_clear_of_what_the_same_call_places() {
        let scene = drawing(json!([
            { "type": "slide", "id": "first" },
            { "type": "slide", "id": "second" },
            { "type": "rectangle", "x": SLOT_WIDTH + 10.0, "y": 10, "width": 100, "height": 100 },
            { "type": "slide", "id": "placed", "x": 2.0 * SLOT_WIDTH, "y": 0 },
            { "type": "slide", "id": "reaching", "x": 0, "y": SLIDE_HEIGHT + SLIDE_GAP, "elements": [
                { "type": "rectangle", "x": 3.0 * SLOT_WIDTH, "y": 10, "width": 100, "height": 100 },
            ] },
        ]));
        let x_of = |id: &str| frame(&scene, id).1[..2].to_vec();
        assert_eq!(x_of("first"), [0.0, 0.0]);
        assert_eq!(x_of("second"), [3.0 * SLOT_WIDTH, 0.0]);
    }

    #[test]
    fn slides_go_below_everything_once_the_grid_is_full() {
        let blocks: Vec<Value> = (0..MAX_SLOT_PROBES)
            .map(|slot| {
                json!({
                    "type": "rectangle",
                    "x": (slot % SLIDES_PER_ROW) as f64 * SLOT_WIDTH,
                    "y": (slot / SLIDES_PER_ROW) as f64 * (SLIDE_HEIGHT + SLIDE_GAP),
                })
            })
            .collect();
        let mut scene = drawing(Value::from(blocks));
        let bottom = scene
            .elements()
            .list()
            .iter()
            .map(|element| element.bounds()[3])
            .fold(0.0, f64::max);
        scene
            .add(&[json!({ "type": "slide", "id": "s" })])
            .expect("the slide is added");
        assert_eq!(frame(&scene, "s").1[..2], [0.0, bottom + SLIDE_GAP]);
    }

    #[test]
    fn an_arrow_on_one_slide_binds_to_a_shape_on_another() {
        let scene = drawing(json!([
            { "type": "slide", "id": "s1", "name": "1", "elements": [
                { "type": "rectangle", "id": "a", "x": 1700, "y": 500, "width": 100, "height": 100 },
                { "type": "arrow", "id": "ab", "x": 1800, "y": 550, "points": [[0, 0], [SLOT_WIDTH - 1700.0, 0]], "start": { "id": "a" }, "end": { "id": "b" } },
            ] },
            { "type": "slide", "id": "s2", "name": "2", "elements": [
                { "type": "rectangle", "id": "b", "x": 100, "y": 500, "width": 100, "height": 100 },
            ] },
        ]));
        let arrow = element(&scene, "ab");
        assert_eq!(
            [End::Start, End::End].map(|end| arrow.binding(end).map(|binding| binding.element_id)),
            [Some("a".to_owned()), Some("b".to_owned())]
        );
        assert_eq!(arrow.str(FRAME_ID), Some("s1"));
    }

    #[test]
    fn slide_text_reads_at_a_slide_size_unless_it_gives_its_own() {
        let scene = drawing(json!([
            { "type": "slide", "elements": [
                { "type": "text", "id": "plain", "text": "Hi" },
                { "type": "text", "id": "sized", "text": "Hi", "fontSize": 48 },
                { "type": "rectangle", "id": "box", "label": { "text": "Hi" } },
            ] },
        ]));
        let size = |id: &str| element(&scene, id).num(FONT_SIZE);
        let label = element(&scene, "box")
            .bound_text_id()
            .expect("the box has a label");
        assert_eq!(
            [size("plain"), size("sized"), size(&label)],
            [Some(SLIDE_FONT_SIZE), Some(48.0), Some(SLIDE_FONT_SIZE)]
        );
    }

    #[test]
    fn slide_numbers_stop_at_the_highest() {
        let mut scene = drawing(json!([{ "type": "slide", "name": "9999 End" }]));
        let refused = scene
            .add(&[json!({ "type": "slide" })])
            .map(|_| ())
            .unwrap_err();
        assert_eq!(
            refused.to_string(),
            DrawingError::Skeleton(format!("elements[0]: {NO_NUMBER_LEFT}")).to_string()
        );
    }

    #[test]
    fn what_slides_hold_counts_against_the_call() {
        let held = vec![json!({ "type": "rectangle" }); MAX_SKELETONS];
        let refused = create(&[json!({ "type": "slide", "elements": held })], None)
            .map(|_| ())
            .unwrap_err();
        assert!(
            matches!(refused, DrawingError::TooManySkeletons { count } if count == MAX_SKELETONS + 1),
            "{refused}"
        );
    }

    #[test_case(json!({ "type": "slide", "children": [] }), format!("a slide takes only {}, not children", SLIDE_FIELDS.join(", ")); "a_frame_field")]
    #[test_case(json!({ "type": "slide", "x": 10 }), BOTH_OR_NEITHER.to_owned(); "x_without_y")]
    #[test_case(json!({ "type": "slide", "width": 0 }), format!("width {NOT_ABOVE_ZERO}"); "no_width")]
    #[test_case(json!({ "type": "slide", "name": 3 }), NOT_A_NAME.to_owned(); "a_number_for_a_name")]
    #[test_case(json!({ "type": "slide", "elements": {} }), NOT_A_LIST.to_owned(); "elements_not_a_list")]
    #[test_case(json!({ "type": "slide", "elements": [3] }), format!(".elements[0] {NOT_AN_OBJECT}"); "an_element_not_an_object")]
    #[test_case(json!({ "type": "slide", "elements": [{ "type": "frame" }] }), format!(".elements[0]: {NOT_ON_A_SLIDE} frame"); "a_frame_in_a_slide")]
    #[test_case(json!({ "type": "slide", "transition": "spin" }), BAD_TRANSITION.to_owned(); "an_unknown_transition")]
    #[test_case(json!({ "type": "slide", "x": FAR, "y": 0, "elements": [{ "type": "rectangle", "x": FAR }] }), format!(".elements[0].x {PAST_THE_LARGEST}"); "past_the_largest_number")]
    #[test_case(json!({ "type": "slide", "x": 0, "y": FAR, "elements": [{ "type": "arrow", "points": [[0, 0], [10, 0]], "end": { "y": FAR } }] }), format!(".elements[0].end.y {PAST_THE_LARGEST}"); "an_end_past_the_largest_number")]
    #[test_case(json!({ "type": "rectangle", "label": { "text": "Hi", "step": 1 } }), format!("label: {STEP_ON_A_LABEL}"); "a_step_on_a_label")]
    fn malformed_slides_are_refused_by_field(skeleton: Value, problem: String) {
        let refused = create(&[skeleton], None).map(|_| ()).unwrap_err();
        assert!(
            matches!(&refused, DrawingError::Skeleton(message) if message.starts_with("elements[0]") && message.contains(&problem)),
            "{refused}"
        );
    }
}
