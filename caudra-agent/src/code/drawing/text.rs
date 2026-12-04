//! Text elements and the labels bound to shapes and arrows, ported from `newTextElement`,
//! `bindTextToContainer` and `textElement.ts` at the pinned version: measuring new text, wrapping
//! a label to its container, growing the container to fit it, and placing it inside.

use std::f64::consts::SQRT_2;

use serde_json::{Map, Value};

use super::DrawingError;
use super::element::{
    ARROW, BOTTOM, CENTER, DIAMOND, ELLIPSE, Element, Elements, LEFT, MIDDLE, RIGHT, STICKY_NOTE,
    TEXT, TOP, new_element, number,
};
use super::geometry::{Point, clamp, js_round, rotate};
use super::linear;
use super::measure::{
    DEFAULT_FONT_FAMILY, DEFAULT_FONT_SIZE, Font, Metrics, line_height, normalize_text,
};
use super::wrap::wrap_text;

const BOUND_TEXT_PADDING: f64 = 5.0;
const ARROW_LABEL_WIDTH_FRACTION: f64 = 0.7;
const ARROW_LABEL_FONT_SIZE_TO_MIN_WIDTH_RATIO: f64 = 11.0;
/// How much wider and taller than its label an arrow grows, in paddings.
const ARROW_PADDINGS: f64 = 8.0;
const DEFAULT_LABEL_POSITION: f64 = 0.5;
pub const LABEL_POSITION: &str = "labelPosition";
const STICKY_NOTE_LABELS: &str =
    "sticky note labels cannot be written yet; edit the note in the editor";

/// Where a new label goes in the element order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// After every element, as `convertToExcalidrawElements` adds them.
    End,
    /// Right above its container, as the editor adds a label to a shape.
    AfterContainer,
}

/// `newTextElement`: a text element measured from `opts`, placed so its alignment point is at
/// `opts.x` and `opts.y`.
pub fn new_text(metrics: &Metrics, opts: &Map<String, Value>) -> Element {
    let truthy = |key: &str, default: f64| {
        opts.get(key)
            .and_then(Value::as_f64)
            .filter(|value| *value != 0.0)
            .unwrap_or(default)
    };
    let word = |key: &str, default: &str| {
        opts.get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or(default)
            .to_owned()
    };
    let font = Font {
        family: truthy("fontFamily", DEFAULT_FONT_FAMILY),
        size: truthy("fontSize", DEFAULT_FONT_SIZE),
    };
    let line_height = truthy("lineHeight", line_height(font.family));
    let text = normalize_text(opts.get("text").and_then(Value::as_str).unwrap_or_default());
    let [width, height] = metrics.measure(&text, font, line_height);
    let text_align = word("textAlign", LEFT);
    let vertical_align = word("verticalAlign", TOP);
    let ratio_x = match text_align.as_str() {
        CENTER => 0.5,
        RIGHT => 1.0,
        _ => 0.0,
    };
    let ratio_y = match vertical_align.as_str() {
        MIDDLE => 0.5,
        BOTTOM => 1.0,
        _ => 0.0,
    };
    let given = |key: &str| opts.get(key).filter(|value| !value.is_null()).cloned();
    let coordinate = |key: &str| opts.get(key).and_then(Value::as_f64).unwrap_or(f64::NAN);
    let mut element = new_element(TEXT, opts);
    element.set("text", Value::String(text.clone()));
    element.set_num("fontSize", font.size);
    element.set("baseFontSize", given("baseFontSize").unwrap_or(Value::Null));
    element.set_num("fontFamily", font.family);
    element.set("textAlign", Value::String(text_align));
    element.set("verticalAlign", Value::String(vertical_align));
    element.set_num("x", coordinate("x") - width * ratio_x);
    element.set_num("y", coordinate("y") - height * ratio_y);
    element.set_num("width", width);
    element.set_num("height", height);
    element.set(
        "containerId",
        opts.get("containerId")
            .filter(|id| id.as_str().is_some_and(|id| !id.is_empty()))
            .cloned()
            .unwrap_or(Value::Null),
    );
    element.set(
        "originalText",
        given("originalText").unwrap_or(Value::String(text)),
    );
    element.set(
        "autoResize",
        given("autoResize").unwrap_or(Value::Bool(true)),
    );
    element.set_num("lineHeight", line_height);
    element.set(LABEL_POSITION, given(LABEL_POSITION).unwrap_or(Value::Null));
    element
}

/// A label's `labelPosition` as `restore` normalizes it: on an arrow, the given position clamped
/// to the path, else its middle; on any other container, none.
pub fn label_position(is_arrow: bool, given: Option<&Value>) -> Value {
    match is_arrow {
        true => number(
            given
                .and_then(Value::as_f64)
                .map_or(DEFAULT_LABEL_POSITION, |position| clamp(position, 0.0, 1.0)),
        ),
        false => Value::Null,
    }
}

/// `bindTextToContainer`: a label from `props` bound to the container, sized and placed in it
/// unless the container is an arrow, whose label is measured along it once it is placed.
pub fn add_label(
    elements: &mut Elements,
    metrics: &Metrics,
    container_id: &str,
    props: &Map<String, Value>,
    placement: Placement,
) -> Result<String, DrawingError> {
    let container = elements
        .get(container_id)
        .ok_or_else(|| DrawingError::UnknownId(container_id.to_owned()))?;
    if container.kind() == STICKY_NOTE {
        return Err(DrawingError::Unsupported(STICKY_NOTE_LABELS.to_owned()));
    }
    let is_arrow = container.is_arrow();
    let mut opts = Map::new();
    opts.insert("x".to_owned(), number(0.0));
    opts.insert("y".to_owned(), number(0.0));
    opts.insert("textAlign".to_owned(), Value::from(CENTER));
    opts.insert("verticalAlign".to_owned(), Value::from(MIDDLE));
    opts.extend(props.clone());
    opts.insert("containerId".to_owned(), Value::from(container_id));
    let stroke = props
        .get("strokeColor")
        .filter(|color| color.as_str().is_some_and(|color| !color.is_empty()))
        .or_else(|| container.get("strokeColor"))
        .cloned()
        .unwrap_or(Value::Null);
    opts.insert("strokeColor".to_owned(), stroke);
    opts.insert(
        LABEL_POSITION.to_owned(),
        label_position(is_arrow, props.get(LABEL_POSITION)),
    );
    if is_arrow {
        opts.insert("angle".to_owned(), number(0.0));
    }
    let label = new_text(metrics, &opts);
    let id = label.id().to_owned();
    if let Some(container) = elements.get_mut(container_id) {
        container.push_bound_text(&id);
    }
    match placement {
        Placement::End => elements.put(label),
        Placement::AfterContainer => elements.insert_after(container_id, label),
    }
    if !is_arrow {
        redraw(elements, metrics, &id)?;
    }
    Ok(id)
}

/// `redrawTextBoundingBox`: rewraps a label to its container, or re-measures free text, growing
/// the container when the label does not fit and placing the label in it.
pub fn redraw(
    elements: &mut Elements,
    metrics: &Metrics,
    text_id: &str,
) -> Result<(), DrawingError> {
    let mut text = elements
        .get(text_id)
        .cloned()
        .ok_or_else(|| DrawingError::UnknownId(text_id.to_owned()))?;
    let container = text.container_id().and_then(|id| elements.get(id)).cloned();
    if container
        .as_ref()
        .is_some_and(|container| container.kind() == STICKY_NOTE)
    {
        return Err(DrawingError::Unsupported(STICKY_NOTE_LABELS.to_owned()));
    }
    let font = text.font();
    let angle = match &container {
        Some(container) if container.is_arrow() => 0.0,
        Some(container) => container.angle(),
        None => text.angle(),
    };
    let wrapped = match (&container, text.auto_resize()) {
        (Some(container), _) => wrap_text(
            metrics,
            text.original_text(),
            font,
            max_width(container, Some(&text)),
        ),
        (None, false) => wrap_text(metrics, text.original_text(), font, text.width()),
        (None, true) => text.text().to_owned(),
    };
    let [measured_width, height] = metrics.measure(&wrapped, font, text.line_height());
    let width = match text.auto_resize() {
        true => measured_width,
        false => text.width(),
    };
    let mut position = [text.x(), text.y()];
    if let Some(mut container) = container {
        let max_height = max_height(&container, &text);
        let max_width = max_width(&container, Some(&text));
        if !container.is_arrow() && height > max_height {
            container.set_num("height", container_dimension(height, container.kind()));
        }
        if measured_width > max_width {
            container.set_num(
                "width",
                container_dimension(measured_width, container.kind()),
            );
        }
        let mut placed = text.clone();
        set_box(&mut placed, &wrapped, width, height, angle);
        position = bound_text_position(&container, &placed);
        elements.put(container);
    }
    set_box(&mut text, &wrapped, width, height, angle);
    text.set_num("x", position[0]);
    text.set_num("y", position[1]);
    elements.put(text);
    Ok(())
}

fn set_box(text: &mut Element, wrapped: &str, width: f64, height: f64, angle: f64) {
    text.set("text", Value::String(wrapped.to_owned()));
    text.set_num("width", width);
    text.set_num("height", height);
    text.set_num("angle", angle);
}

/// `handleBindTextResize` after a resize from a corner: rewraps the container's label to its new
/// width, grows a shape (never an arrow) down to fit it, and places it.
pub fn fit_label(
    elements: &mut Elements,
    metrics: &Metrics,
    container_id: &str,
) -> Result<(), DrawingError> {
    let Some(mut container) = elements.get(container_id).cloned() else {
        return Ok(());
    };
    if container.kind() == STICKY_NOTE {
        return Err(DrawingError::Unsupported(STICKY_NOTE_LABELS.to_owned()));
    }
    let Some(mut text) = container
        .bound_text_id()
        .and_then(|id| elements.get(&id))
        .cloned()
        .filter(|text| !text.text().is_empty())
    else {
        return Ok(());
    };
    let font = text.font();
    let max_height = max_height(&container, &text);
    let wrapped = wrap_text(
        metrics,
        text.original_text(),
        font,
        max_width(&container, Some(&text)),
    );
    let [width, height] = metrics.measure(&wrapped, font, text.line_height());
    if !container.is_arrow() && height > max_height {
        let container_height = container_dimension(height, container.kind());
        let delta = (container.height() - container_height) / 2.0;
        let angle = container.angle();
        let (x, y) = (
            container.x() + delta * angle.sin(),
            container.y() + delta * (1.0 - angle.cos()),
        );
        container.set_num("height", container_height);
        container.set_num("x", x);
        container.set_num("y", y);
        elements.put(container.clone());
    }
    text.set("text", Value::String(wrapped));
    text.set_num("width", width);
    text.set_num("height", height);
    if !container.is_arrow() {
        let [x, y] = bound_text_position(&container, &text);
        text.set_num("x", x);
        text.set_num("y", y);
    }
    elements.put(text);
    Ok(())
}

/// Whether `label`'s text, wrapped and measured as the editor lays it out in `container`, runs
/// past the room the container leaves it by more than `slack` pixels.
pub fn overflows(metrics: &Metrics, container: &Element, label: &Element, slack: f64) -> bool {
    let font = label.font();
    let room = max_width(container, Some(label));
    let wrapped = wrap_text(metrics, label.original_text(), font, room);
    let [width, height] = metrics.measure(&wrapped, font, label.line_height());
    width > room + slack || height > max_height(container, label) + slack
}

/// `getBoundTextMaxWidth`.
pub fn max_width(container: &Element, label: Option<&Element>) -> f64 {
    let width = container.width();
    if container.is_arrow() {
        let font_size = label.map_or(DEFAULT_FONT_SIZE, |label| label.font().size);
        return (ARROW_LABEL_WIDTH_FRACTION * width)
            .max(font_size * ARROW_LABEL_FONT_SIZE_TO_MIN_WIDTH_RATIO);
    }
    match container.kind() {
        ELLIPSE => js_round(width / 2.0 * SQRT_2) - BOUND_TEXT_PADDING * 2.0,
        DIAMOND => js_round(width / 2.0) - BOUND_TEXT_PADDING * 2.0,
        _ => width - BOUND_TEXT_PADDING * 2.0,
    }
}

/// `getBoundTextMaxHeight`.
fn max_height(container: &Element, label: &Element) -> f64 {
    let height = container.height();
    if container.is_arrow() {
        return match height - BOUND_TEXT_PADDING * ARROW_PADDINGS * 2.0 <= 0.0 {
            true => label.height(),
            false => height,
        };
    }
    match container.kind() {
        ELLIPSE => js_round(height / 2.0 * SQRT_2) - BOUND_TEXT_PADDING * 2.0,
        DIAMOND => js_round(height / 2.0) - BOUND_TEXT_PADDING * 2.0,
        _ => height - BOUND_TEXT_PADDING * 2.0,
    }
}

/// `computeContainerDimensionForBoundText`: the container size that fits a label this big.
fn container_dimension(dimension: f64, kind: &str) -> f64 {
    let dimension = dimension.ceil();
    let padding = BOUND_TEXT_PADDING * 2.0;
    match kind {
        ELLIPSE => js_round((dimension + padding) / SQRT_2 * 2.0),
        ARROW => dimension + padding * ARROW_PADDINGS,
        DIAMOND => 2.0 * (dimension + padding),
        _ => dimension + padding,
    }
}

/// `getContainerCoords`: the top left of the box a shape's label is laid out in.
fn container_coords(container: &Element) -> Point {
    let mut offset = [BOUND_TEXT_PADDING, BOUND_TEXT_PADDING];
    match container.kind() {
        ELLIPSE => {
            offset[0] += container.width() / 2.0 * (1.0 - SQRT_2 / 2.0);
            offset[1] += container.height() / 2.0 * (1.0 - SQRT_2 / 2.0);
        }
        DIAMOND => {
            offset[0] += container.width() / 4.0;
            offset[1] += container.height() / 4.0;
        }
        _ => {}
    }
    [container.x() + offset[0], container.y() + offset[1]]
}

/// `computeBoundTextPosition`: where a label of this size sits in its container.
fn bound_text_position(container: &Element, label: &Element) -> Point {
    if container.is_arrow() {
        return linear::label_position(container, label);
    }
    let [left, top] = container_coords(container);
    let max_height = max_height(container, label);
    let max_width = max_width(container, Some(label));
    let y = match label.vertical_align() {
        TOP => top,
        BOTTOM => top + (max_height - label.height()),
        _ => top + (max_height / 2.0 - label.height() / 2.0),
    };
    let x = match label.text_align() {
        LEFT => left,
        RIGHT => left + (max_width - label.width()),
        _ => left + (max_width / 2.0 - label.width() / 2.0),
    };
    let angle = container.angle();
    if angle == 0.0 {
        return [x, y];
    }
    let content_center = [left + max_width / 2.0, top + max_height / 2.0];
    let text_center = [x + label.width() / 2.0, y + label.height() / 2.0];
    let [rx, ry] = rotate(text_center, content_center, angle);
    [rx - label.width() / 2.0, ry - label.height() / 2.0]
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    #[test_case(40.0, "rectangle" => 50.0; "rectangle")]
    #[test_case(40.4, "rectangle" => 51.0; "rounds_the_label_up")]
    #[test_case(40.0, "ellipse" => 71.0; "ellipse")]
    #[test_case(40.0, "diamond" => 100.0; "diamond")]
    fn containers_grow_to_fit_their_labels(dimension: f64, kind: &str) -> f64 {
        container_dimension(dimension, kind)
    }

    #[test]
    fn a_label_centers_in_its_rectangle() {
        let container = Element::from_map(
            json!({ "type": "rectangle", "x": 0, "y": 0, "width": 200, "height": 80, "angle": 0 })
                .as_object()
                .cloned()
                .unwrap(),
        );
        let label = Element::from_map(
            json!({ "type": "text", "width": 100, "height": 25, "textAlign": "center", "verticalAlign": "middle" })
                .as_object()
                .cloned()
                .unwrap(),
        );
        assert_eq!(bound_text_position(&container, &label), [50.0, 27.5]);
    }
}
