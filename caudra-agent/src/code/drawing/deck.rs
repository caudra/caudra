//! Slide decks from skeletons: a `slide` skeleton unfolds into a frame of the slide's size and the
//! elements it holds, given relative to its top left, and every skeleton's `notes`, `hidden`,
//! `transition` and `step` move into its `customData.slide`.

use std::borrow::Cow;

use serde_json::{Map, Value};

use super::DrawingError;
use super::edit::{CAMERA_UPDATE, DELETE, RESTORE_CHECKPOINT};
use super::element::{Elements, FRAME, MAGIC_FRAME, number, random_id};
use super::geometry::{Bounds, Point};
use super::skeleton::{Placed, kind_of, numbers};
use super::slides::{
    HIDDEN, NOTES, SETTINGS, TRANSITION, check_custom_data, check_setting, leading_number,
    overlaps, set_setting, slides_of,
};

pub const SLIDE: &str = "slide";
const ELEMENTS: &str = "elements";
const NAME: &str = "name";
const CUSTOM_DATA: &str = "customData";
/// A slide's size when its skeleton gives none: 16:9.
const SLIDE_WIDTH: f64 = 1920.0;
const SLIDE_HEIGHT: f64 = 1080.0;
/// The space the grid of slides leaves between them.
const SLIDE_GAP: f64 = 200.0;
/// The slides one row of the grid holds before the next row starts below it.
const SLIDES_PER_ROW: usize = 4;
/// How many places of the grid a slide may take before it goes below everything instead.
const MAX_GRID_SLOTS: usize = 10_000;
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
const BOTH_OR_NEITHER: &str = "give a slide both x and y, or neither to place it after the others";
const NOT_A_LIST: &str = "elements must be a list of element skeletons";
const NOT_A_NAME: &str = "name must be a string";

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

/// What placing and naming new slides needs: the highest slide number so far and the areas taken.
struct Deck {
    highest: u64,
    origin: Point,
    taken: Vec<Bounds>,
}

impl Deck {
    fn of(elements: &Elements, placed: &[Placed<'_>]) -> Self {
        let slides = slides_of(elements.list());
        let given = placed
            .iter()
            .filter(|entry| matches!(kind_of(&entry.skeleton), SLIDE | FRAME | MAGIC_FRAME))
            .filter_map(|entry| entry.skeleton.get(NAME)?.as_str());
        Self {
            highest: slides
                .iter()
                .filter_map(|slide| slide.number)
                .chain(given.filter_map(leading_number))
                .max()
                .unwrap_or_default(),
            origin: slides
                .first()
                .map_or([0.0, 0.0], |slide| [slide.bounds[0], slide.bounds[1]]),
            taken: elements
                .list()
                .iter()
                .filter(|element| !element.is_deleted())
                .map(|element| element.bounds())
                .filter(|bounds| bounds.iter().all(|edge| edge.is_finite()))
                .collect(),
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
            Some(_) => Err(entry.refused(format!("{key} must be above 0"))),
        };
        let (width, height) = (size("width", SLIDE_WIDTH)?, size("height", SLIDE_HEIGHT)?);
        let [x, y] = match (given(skeleton, "x"), given(skeleton, "y")) {
            (Some(x), Some(y)) => [x, y],
            (None, None) => self.free_place(width, height),
            _ => return Err(entry.refused(BOTH_OR_NEITHER)),
        };
        self.taken.push([x, y, x + width, y + height]);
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
                return Err(DrawingError::Skeleton(format!("{path} is not an object")));
            };
            let kind = kind_of(&element);
            if NOT_IN_A_SLIDE.contains(&kind) {
                return Err(DrawingError::Skeleton(format!(
                    "{path}: a slide cannot hold a {kind}; add it beside the slide"
                )));
            }
            shift(&mut element, [x, y], true);
            for end in ["start", "end"] {
                if let Some(Value::Object(end)) = element.get_mut(end) {
                    shift(end, [x, y], false);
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
            Some(Value::String(name)) => name.trim(),
            Some(_) => return Err(entry.refused(NOT_A_NAME)),
        };
        if leading_number(name).is_some() {
            return Ok(name.to_owned());
        }
        self.highest = self.highest.saturating_add(1);
        Ok(match name.is_empty() {
            true => self.highest.to_string(),
            false => format!("{} {name}", self.highest),
        })
    }

    /// The first place of the grid, rows of [`SLIDES_PER_ROW`] from the first slide's top left,
    /// where a slide this big overlaps nothing, or below everything when none is free.
    fn free_place(&self, width: f64, height: f64) -> Point {
        let [left, top] = self.origin;
        (0..MAX_GRID_SLOTS)
            .map(|slot| {
                [
                    left + (slot % SLIDES_PER_ROW) as f64 * (width + SLIDE_GAP),
                    top + (slot / SLIDES_PER_ROW) as f64 * (height + SLIDE_GAP),
                ]
            })
            .find(|&[x, y]| {
                let area = [x, y, x + width, y + height];
                !self.taken.iter().any(|&taken| overlaps(area, taken))
            })
            .unwrap_or_else(|| {
                let bottom = self.taken.iter().map(|taken| taken[3]).fold(top, f64::max);
                [left, bottom + SLIDE_GAP]
            })
    }
}

fn given(skeleton: &Map<String, Value>, key: &str) -> Option<f64> {
    skeleton.get(key).and_then(Value::as_f64)
}

/// Moves a skeleton given relative to a slide's top left by `by`. With `placed`, a skeleton
/// without `x` or `y` takes the slide's.
fn shift(skeleton: &mut Map<String, Value>, by: Point, placed: bool) {
    for (key, offset) in ["x", "y"].into_iter().zip(by) {
        let moved = match skeleton.get(key) {
            None | Some(Value::Null) => placed.then_some(offset),
            Some(value) => value.as_f64().map(|value| value + offset),
        };
        if let Some(moved) = moved {
            skeleton.insert(key.to_owned(), number(moved));
        }
    }
}

/// The skeleton with its slide settings moved into its `customData.slide`, beside any
/// `customData` it gives.
fn settled(entry: Placed<'_>) -> Result<Placed<'_>, DrawingError> {
    if !SETTINGS.iter().any(|key| entry.skeleton.contains_key(*key)) {
        return Ok(entry);
    }
    check_custom_data(entry.skeleton.get(CUSTOM_DATA)).map_err(|problem| entry.refused(problem))?;
    let kind = kind_of(&entry.skeleton).to_owned();
    let mut fields = entry.skeleton.as_ref().clone();
    for key in SETTINGS {
        if let Some(value) = fields.remove(key) {
            check_setting(&kind, key, &value).map_err(|problem| entry.refused(problem))?;
            set_setting(&mut fields, key, &value);
        }
    }
    Ok(Placed::new(entry.path, Cow::Owned(fields)))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::super::edit::create;
    use super::super::element::{Element, End, FRAME_ID};
    use super::super::scene::Scene;
    use super::*;

    const SLOT_WIDTH: f64 = SLIDE_WIDTH + SLIDE_GAP;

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

    #[test]
    fn slides_take_the_next_numbers_and_free_places() {
        let mut scene = drawing(json!([
            { "type": "slide", "id": "s1", "name": "1 Intro", "elements": [{ "type": "rectangle", "id": "a", "x": 10, "y": 20 }] },
        ]));
        scene
            .add(&[
                json!({ "type": "slide", "id": "s2", "name": "Goals", "elements": [{ "type": "rectangle", "id": "b", "x": 10, "y": 20, "step": 2 }] }),
                json!({ "type": "slide", "id": "s3", "hidden": true }),
            ])
            .expect("the slides are added");
        let full = |x: f64| [x, 0.0, SLIDE_WIDTH, SLIDE_HEIGHT];
        assert_eq!(frame(&scene, "s1"), (Some("1 Intro".to_owned()), full(0.0)));
        assert_eq!(
            frame(&scene, "s2"),
            (Some("2 Goals".to_owned()), full(SLOT_WIDTH))
        );
        assert_eq!(
            frame(&scene, "s3"),
            (Some("3".to_owned()), full(2.0 * SLOT_WIDTH))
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
    fn an_arrow_on_one_slide_binds_to_a_shape_on_another() {
        let scene = drawing(json!([
            { "type": "slide", "name": "1", "elements": [
                { "type": "rectangle", "id": "a", "x": 1700, "y": 500, "width": 100, "height": 100 },
                { "type": "arrow", "id": "ab", "x": 1800, "y": 550, "points": [[0, 0], [SLOT_WIDTH - 1700.0, 0]], "start": { "id": "a" }, "end": { "id": "b" } },
            ] },
            { "type": "slide", "name": "2", "elements": [
                { "type": "rectangle", "id": "b", "x": 100, "y": 500, "width": 100, "height": 100 },
            ] },
        ]));
        let arrow = element(&scene, "ab");
        assert_eq!(
            [End::Start, End::End].map(|end| arrow.binding(end).map(|binding| binding.element_id)),
            [Some("a".to_owned()), Some("b".to_owned())]
        );
    }

    #[test_case(json!({ "type": "slide", "children": [] }), "not children"; "a_frame_field")]
    #[test_case(json!({ "type": "slide", "x": 10 }), BOTH_OR_NEITHER; "x_without_y")]
    #[test_case(json!({ "type": "slide", "width": 0 }), "width must be above 0"; "no_width")]
    #[test_case(json!({ "type": "slide", "name": 3 }), NOT_A_NAME; "a_number_for_a_name")]
    #[test_case(json!({ "type": "slide", "elements": {} }), NOT_A_LIST; "elements_not_a_list")]
    #[test_case(json!({ "type": "slide", "elements": [{ "type": "frame" }] }), "elements[0].elements[0]: a slide cannot hold a frame"; "a_frame_in_a_slide")]
    #[test_case(json!({ "type": "slide", "transition": "spin" }), "transition must be"; "an_unknown_transition")]
    fn malformed_slides_are_refused_by_field(skeleton: Value, problem: &str) {
        let refused = create(&[skeleton], None).map(|_| ()).unwrap_err();
        assert!(
            matches!(&refused, DrawingError::Skeleton(message) if message.starts_with("elements[0]") && message.contains(problem)),
            "{refused}"
        );
    }
}
