//! `drawing.slides`: a drawing's slides in the order Present shows them, each with what makes it
//! hard to present, and what is amiss with the deck as a whole.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::Serialize;

use super::DrawingError;
use super::describe::{Area, capped, quoted};
use super::element::{DIAMOND, ELLIPSE, Element, FRAME_ID, RECTANGLE, TEXT};
use super::geometry::Bounds;
use super::measure::metrics;
use super::scene::Scene;
use super::slides::{
    Slide, first_by_id, is_frame, overlaps, shown_from, shown_on, slides_of, turned_box,
};
use super::text::overflows;

/// The most slides one answer lists.
pub const MAX_LISTED_SLIDES: usize = 100;
/// The most ids or numbers one issue names before it counts the rest.
const MAX_NAMED: usize = 5;
/// How far a size may stray, as a share of it, and still count as the same.
const SIZE_TOLERANCE: f64 = 0.01;
const WIDESCREEN: f64 = 16.0 / 9.0;
/// The slide width the smallest readable font size is given for.
const REFERENCE_WIDTH: f64 = 1920.0;
const MIN_FONT_SIZE: f64 = 24.0;
const MAX_WORDS: usize = 80;
/// How far, in pixels, an element may reach past its frame's edge or a label past its shape's room.
const EDGE_SLACK: f64 = 1.0;
/// What a slide's notes put where Present moves to the next step.
pub const STEP_MARKER: &str = "[step]";
/// What may follow a frame name's number before its title, as in `2. Goals` or `3 - Plan`.
const NUMBER_SEPARATORS: &[char] = &['.', ')', ':', '-', '–', '—'];
const SHAPES: [&str; 3] = [RECTANGLE, ELLIPSE, DIAMOND];
pub const DUPLICATE_NUMBER: &str = "slides share a number; renumber them so each has its own";
pub const MISSING_NUMBERS: &str =
    "the slide numbers skip some; number the slides from 1 without gaps";
pub const UNNUMBERED: &str =
    "frames whose names start with no number show after the numbered ones; number them";
pub const MIXED_SIZES: &str = "slides differ in size from the first; give them all one size";
pub const STRADDLES: &str =
    "elements in no frame overlap more than one slide and show on each; put each in one frame";
pub const NOT_WIDESCREEN: &str = "the slide is not 16:9; 1920 by 1080 suits most screens";
pub const SPILLS: &str = "elements reach past the frame's edge, where Present cuts them off";
pub const SMALL_TEXT: &str = "text is too small to read at 1920 wide; make it 24 px or more";
pub const OVERFLOWS: &str =
    "labels do not fit their shapes; make the shapes bigger or the text shorter";
pub const EMPTY: &str = "the slide is empty";
pub const WORDY: &str =
    "the slide has more words than an audience reads; move some to its notes or another slide";
pub const STEP_GAPS: &str =
    "the steps skip numbers, so some clicks show nothing new; number them from 1 without gaps";
pub const EXTRA_MARKERS: &str = "the notes have more [step] markers than the slide has steps";

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Deck {
    /// Always true: names, notes and ids come from the file.
    pub untrusted: bool,
    /// Slides in the drawing, hidden ones included.
    pub count: usize,
    pub slides: Vec<SlideReport>,
    /// What is amiss with the deck as a whole.
    pub issues: Vec<String>,
    /// Slides past [`MAX_LISTED_SLIDES`].
    #[serde(skip_serializing_if = "is_zero")]
    pub more: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SlideReport {
    /// The number the frame's name starts with.
    pub number: Option<u64>,
    pub id: String,
    /// The frame's name after its number.
    pub title: Option<String>,
    #[serde(rename = "box")]
    pub area: Area,
    /// The clicks Present takes to show all of the slide.
    pub steps: u64,
    pub notes: Option<String>,
    pub hidden: bool,
    pub transition: Option<&'static str>,
    pub issues: Vec<String>,
}

impl Scene {
    pub fn slides(&self) -> Result<Deck, DrawingError> {
        let list = self.elements().list();
        let slides = slides_of(list);
        let by_id = first_by_id(list);
        let reports = slides
            .iter()
            .take(MAX_LISTED_SLIDES)
            .map(|slide| report(list, slide, &by_id))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Deck {
            untrusted: true,
            count: slides.len(),
            more: slides.len() - reports.len(),
            slides: reports,
            issues: deck_issues(list, &slides),
        })
    }
}

fn report(
    list: &[Element],
    slide: &Slide<'_>,
    by_id: &HashMap<&str, &Element>,
) -> Result<SlideReport, DrawingError> {
    let shown = shown_on(list, slide);
    let steps = shown
        .iter()
        .map(|element| shown_from(element, by_id))
        .max()
        .unwrap_or_default();
    let mut issues = Vec::new();
    let [left, top, right, bottom] = slide.bounds;
    let (width, height) = (right - left, bottom - top);
    if height > 0.0 && !near(width / height, WIDESCREEN) {
        issues.push(format!("{NOT_WIDESCREEN}: it is {}", size(slide.bounds)));
    }
    let frame_id = slide.frame.id();
    let spilling = list.iter().filter(|element| {
        !element.is_deleted()
            && !is_frame(element)
            && element.container_id().is_none()
            && element.str(FRAME_ID) == Some(frame_id)
            && !within(turned_box(element), slide.bounds)
    });
    named_issue(&mut issues, SPILLS, spilling);
    let texts: Vec<&Element> = shown
        .iter()
        .copied()
        .filter(|element| element.kind() == TEXT && !element.original_text().trim().is_empty())
        .collect();
    let scale = match width > 0.0 {
        true => REFERENCE_WIDTH / width,
        false => 1.0,
    };
    named_issue(
        &mut issues,
        SMALL_TEXT,
        texts
            .iter()
            .copied()
            .filter(|text| text.font().size * scale < MIN_FONT_SIZE),
    );
    let metrics = metrics()?;
    let overflowing = texts.iter().copied().filter(|label| {
        label
            .container_id()
            .and_then(|container| by_id.get(container))
            .is_some_and(|container| {
                SHAPES.contains(&container.kind())
                    && overflows(metrics, container, label, EDGE_SLACK)
            })
    });
    named_issue(&mut issues, OVERFLOWS, overflowing);
    if shown.iter().all(|element| element.id() == frame_id) {
        issues.push(EMPTY.to_owned());
    }
    let words: usize = texts
        .iter()
        .map(|text| text.original_text().split_whitespace().count())
        .sum();
    if words > MAX_WORDS {
        issues.push(format!("{WORDY}: {words} words, over {MAX_WORDS}"));
    }
    let used: BTreeSet<u64> = shown
        .iter()
        .map(|element| shown_from(element, by_id))
        .filter(|step| *step > 0)
        .collect();
    let skipped = steps.saturating_sub(used.len() as u64);
    if skipped > 0 {
        let missing = (1..steps)
            .filter(|step| !used.contains(step))
            .map(|step| step.to_string());
        issues.push(format!(
            "{STEP_GAPS}: {}",
            listed(missing, skipped as usize)
        ));
    }
    let markers = slide
        .settings
        .notes
        .as_deref()
        .map_or(0, |notes| notes.matches(STEP_MARKER).count());
    if markers as u64 > steps {
        issues.push(format!("{EXTRA_MARKERS}: {markers} markers, {steps} steps"));
    }
    Ok(SlideReport {
        number: slide.number,
        id: capped(frame_id),
        title: slide.frame.str("name").and_then(title).map(capped),
        area: Area::of(slide.bounds),
        steps,
        notes: slide.settings.notes.as_deref().map(capped),
        hidden: slide.settings.hidden,
        transition: slide.settings.transition,
        issues,
    })
}

fn deck_issues(list: &[Element], slides: &[Slide<'_>]) -> Vec<String> {
    let mut issues = Vec::new();
    let mut by_number: BTreeMap<u64, Vec<&Element>> = BTreeMap::new();
    for slide in slides {
        if let Some(number) = slide.number {
            by_number.entry(number).or_default().push(slide.frame);
        }
    }
    for (number, frames) in by_number.iter().filter(|(_, frames)| frames.len() > 1) {
        issues.push(format!(
            "{DUPLICATE_NUMBER}: {number} ({})",
            listed(frames.iter().map(|frame| quoted(frame.id())), frames.len())
        ));
    }
    if let Some(&highest) = by_number.keys().next_back() {
        let missing = highest.saturating_sub(by_number.range(1..).count() as u64);
        if missing > 0 {
            let skipped = (1..highest)
                .filter(|number| !by_number.contains_key(number))
                .map(|number| number.to_string());
            issues.push(format!(
                "{MISSING_NUMBERS}: {}",
                listed(skipped, usize::try_from(missing).unwrap_or(usize::MAX))
            ));
        }
    }
    if !by_number.is_empty() {
        let unnumbered = slides
            .iter()
            .filter(|slide| slide.number.is_none())
            .map(|slide| slide.frame);
        named_issue(&mut issues, UNNUMBERED, unnumbered);
    }
    if let Some((first, rest)) = slides.split_first() {
        let [width, height] = dimensions(first.bounds);
        let odd = rest.iter().filter(|slide| {
            let [other_width, other_height] = dimensions(slide.bounds);
            !near(other_width, width) || !near(other_height, height)
        });
        let odd: Vec<String> = odd
            .map(|slide| format!("{} {}", quoted(slide.frame.id()), size(slide.bounds)))
            .collect();
        if !odd.is_empty() {
            let count = odd.len();
            issues.push(format!(
                "{MIXED_SIZES} ({}): {}",
                size(first.bounds),
                listed(odd.into_iter(), count)
            ));
        }
    }
    let straddling = list.iter().filter(|element| {
        !element.is_deleted()
            && !is_frame(element)
            && element.container_id().is_none()
            && element.str(FRAME_ID).is_none_or(str::is_empty)
            && slides
                .iter()
                .filter(|slide| overlaps(turned_box(element), slide.bounds))
                .nth(1)
                .is_some()
    });
    named_issue(&mut issues, STRADDLES, straddling);
    issues
}

/// Adds `message` naming the elements, when there are any.
fn named_issue<'a>(
    issues: &mut Vec<String>,
    message: &str,
    elements: impl Iterator<Item = &'a Element>,
) {
    let ids: Vec<String> = elements.map(|element| quoted(element.id())).collect();
    if !ids.is_empty() {
        let count = ids.len();
        issues.push(format!("{message}: {}", listed(ids.into_iter(), count)));
    }
}

/// The first [`MAX_NAMED`] of `count` items, then how many more there are.
fn listed(items: impl Iterator<Item = String>, count: usize) -> String {
    let mut named = items.take(MAX_NAMED).collect::<Vec<_>>().join(", ");
    if count > MAX_NAMED {
        named.push_str(&format!(" and {} more", count - MAX_NAMED));
    }
    named
}

/// A frame name's title: what follows its number and the marks after it, or `None` when nothing
/// does.
fn title(name: &str) -> Option<&str> {
    let title = name
        .trim_start()
        .trim_start_matches(|character: char| character.is_ascii_digit())
        .trim_start_matches(|character: char| {
            character.is_whitespace() || NUMBER_SEPARATORS.contains(&character)
        })
        .trim_end();
    (!title.is_empty()).then_some(title)
}

fn within(inner: Bounds, outer: Bounds) -> bool {
    inner[0] >= outer[0] - EDGE_SLACK
        && inner[1] >= outer[1] - EDGE_SLACK
        && inner[2] <= outer[2] + EDGE_SLACK
        && inner[3] <= outer[3] + EDGE_SLACK
}

fn dimensions([left, top, right, bottom]: Bounds) -> [f64; 2] {
    [right - left, bottom - top]
}

fn size(bounds: Bounds) -> String {
    let [width, height] = dimensions(bounds);
    format!("{}×{}", width.round(), height.round())
}

fn near(value: f64, expected: f64) -> bool {
    (value - expected).abs() <= expected.abs() * SIZE_TOLERANCE
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::super::edit::create;
    use super::super::element::ARROW;
    use super::*;

    fn deck(elements: Value) -> Deck {
        let elements = elements.as_array().cloned().unwrap_or_default();
        create(&elements, None)
            .expect("the drawing is created")
            .0
            .slides()
            .expect("the slides are read")
    }

    fn slide(name: &str, x: f64, elements: Value) -> Value {
        json!({ "type": "slide", "name": name, "x": x, "y": 0, "elements": elements })
    }

    fn title_text() -> Value {
        json!({ "type": "text", "x": 100, "y": 100, "text": "Title", "fontSize": 48 })
    }

    fn starting_with<'a>(issues: &'a [String], message: &str) -> Option<&'a String> {
        issues.iter().find(|issue| issue.starts_with(message))
    }

    #[test]
    fn a_clean_deck_has_no_issues() {
        let deck = deck(json!([
            slide("1 Intro", 0.0, json!([title_text()])),
            slide("2 Goals", 2200.0, json!([title_text()])),
        ]));
        assert_eq!(deck.issues, Vec::<String>::new());
        assert!(
            deck.slides.iter().all(|slide| slide.issues.is_empty()),
            "{deck:?}"
        );
        assert_eq!(
            deck.slides
                .iter()
                .map(|slide| slide.title.as_deref())
                .collect::<Vec<_>>(),
            [Some("Intro"), Some("Goals")]
        );
    }

    #[test_case(json!([slide("1 A", 0.0, json!([title_text()])), slide("1 B", 2200.0, json!([title_text()]))]), DUPLICATE_NUMBER; "a_shared_number")]
    #[test_case(json!([slide("1 A", 0.0, json!([title_text()])), slide("3 B", 2200.0, json!([title_text()]))]), MISSING_NUMBERS; "a_gap")]
    #[test_case(json!([slide("1 A", 0.0, json!([title_text()])), { "type": "frame", "name": "Extra", "x": 2200, "y": 0, "width": 1920, "height": 1080, "children": [] }]), UNNUMBERED; "an_unnumbered_frame")]
    #[test_case(json!([slide("1 A", 0.0, json!([title_text()])), { "type": "slide", "name": "2 B", "x": 2200, "y": 0, "width": 1920, "height": 1200, "elements": [title_text()] }]), MIXED_SIZES; "mixed_sizes")]
    #[test_case(json!([slide("1 A", 0.0, json!([title_text()])), slide("2 B", 2000.0, json!([title_text()])), { "type": "rectangle", "x": 1900, "y": 10, "width": 120, "height": 50 }]), STRADDLES; "a_free_shape_over_two_slides")]
    fn deck_issues_name_what_is_amiss(elements: Value, message: &str) {
        let deck = deck(elements);
        assert!(
            starting_with(&deck.issues, message).is_some(),
            "{:?}",
            deck.issues
        );
    }

    #[test_case(json!({ "type": "slide", "name": "1", "width": 1000, "height": 1000, "elements": [title_text()] }), NOT_WIDESCREEN; "square")]
    #[test_case(slide("1", 0.0, json!([{ "type": "rectangle", "x": 1800, "y": 10, "width": 300, "height": 50 }])), SPILLS; "spilling")]
    #[test_case(slide("1", 0.0, json!([{ "type": "text", "x": 10, "y": 10, "text": "Fine print", "fontSize": 16 }])), SMALL_TEXT; "small_text")]
    #[test_case(slide("1", 0.0, json!([])), EMPTY; "empty")]
    #[test_case(slide("1", 0.0, json!([{ "type": "text", "x": 10, "y": 10, "fontSize": 28, "text": "word ".repeat(MAX_WORDS + 1) }])), WORDY; "wordy")]
    #[test_case(slide("1", 0.0, json!([title_text(), { "type": "rectangle", "x": 10, "y": 400, "step": 1 }, { "type": "rectangle", "x": 300, "y": 400, "step": 3 }])), STEP_GAPS; "a_skipped_step")]
    #[test_case(json!({ "type": "slide", "name": "1", "x": 0, "y": 0, "notes": "One [step] two [step] three", "elements": [title_text(), { "type": "rectangle", "x": 10, "y": 400, "step": 1 }] }), EXTRA_MARKERS; "extra_markers")]
    fn slide_issues_name_what_is_amiss(skeleton: Value, message: &str) {
        let deck = deck(json!([skeleton]));
        assert!(
            starting_with(&deck.slides[0].issues, message).is_some(),
            "{:?}",
            deck.slides[0].issues
        );
    }

    #[test]
    fn a_label_that_no_longer_fits_its_shape_overflows() {
        let mut scene = create(
            &[slide("1", 0.0, json!([{ "type": "rectangle", "id": "r", "x": 100, "y": 100, "width": 300, "height": 100, "label": { "text": "A label that fits", "fontSize": 28 } }]))],
            None,
        )
        .expect("the drawing is created")
        .0;
        let fits = scene.slides().expect("the slides are read");
        assert!(
            starting_with(&fits.slides[0].issues, OVERFLOWS).is_none(),
            "{:?}",
            fits.slides[0].issues
        );
        scene
            .elements
            .get_mut("r")
            .expect("r is there")
            .set_num("height", 30.0);
        let overflowing = scene.slides().expect("the slides are read");
        assert!(
            starting_with(&overflowing.slides[0].issues, OVERFLOWS).is_some(),
            "{:?}",
            overflowing.slides[0].issues
        );
    }

    #[test]
    fn an_arrow_between_slides_is_no_free_shape_over_both_when_held() {
        let deck = deck(json!([
            slide(
                "1 A",
                0.0,
                json!([title_text(), { "type": ARROW, "x": 1800, "y": 500, "points": [[0, 0], [100, 0]] }])
            ),
            slide("2 B", 2200.0, json!([title_text()])),
        ]));
        assert!(
            starting_with(&deck.issues, STRADDLES).is_none(),
            "{:?}",
            deck.issues
        );
    }

    #[test]
    fn long_decks_list_their_first_slides() {
        let slides: Vec<Value> = (0..MAX_LISTED_SLIDES + 2)
            .map(|_| json!({ "type": "slide", "elements": [title_text()] }))
            .collect();
        let deck = deck(Value::from(slides));
        assert_eq!(
            (deck.slides.len(), deck.more, deck.count),
            (MAX_LISTED_SLIDES, 2, MAX_LISTED_SLIDES + 2)
        );
    }

    #[test_case("2. Goals" => Some("Goals"); "dotted")]
    #[test_case("3 - Plan " => Some("Plan"); "dashed")]
    #[test_case("4" => None; "number_alone")]
    #[test_case("Appendix" => Some("Appendix"); "unnumbered")]
    fn titles_follow_the_number(name: &str) -> Option<&str> {
        title(name)
    }
}
