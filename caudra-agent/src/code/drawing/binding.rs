//! Arrows bound to shapes, ported from `binding.ts` at the pinned version: the `fixedPoint` an end
//! binds at, binding and unbinding an end, and placing bound ends on the outlines of what they are
//! bound to when either moves.

use super::DrawingError;
use super::element::{Binding, Element, Elements, End, INSIDE};
use super::geometry::{
    PRECISION, Point, clamp, distance, distance_sq, normalize, points_equal, rotate, scale,
    translate, vector_from,
};
use super::linear;
use super::measure::Metrics;
use super::outline::Outline;
use super::text;

const MIN_BINDABLE_SIZE: f64 = 1.0;
const BASE_ARROW_MIN_LENGTH: f64 = 10.0;
const MIN_BOUND_END_EXTENSION: f64 = 100.0;
const FIXED_POINT_BOUND: f64 = 10.0;
const FIXED_POINT_EPSILON: f64 = 0.0001;
const CENTER_RATIO: f64 = 0.5;
/// What a ratio of exactly one half becomes, so a bound arrow's heading does not flip.
const OFF_CENTER: f64 = 0.5001;
pub const ELBOW_ARROWS: &str = "elbow arrows cannot be rerouted yet; change them in the editor";

/// `normalizeFixedPoint`: ratios clamped near the element and kept off its exact middle.
fn normalize_fixed_point(point: Option<[f64; 2]>) -> [f64; 2] {
    match point.filter(|point| point.iter().all(|ratio| ratio.is_finite())) {
        None => [OFF_CENTER, OFF_CENTER],
        Some(point) => point.map(|ratio| {
            let ratio = clamp(ratio, -FIXED_POINT_BOUND, FIXED_POINT_BOUND);
            match (ratio - CENTER_RATIO).abs() < FIXED_POINT_EPSILON {
                true => OFF_CENTER,
                false => ratio,
            }
        }),
    }
}

/// `getGlobalFixedPointForBindableElement`.
fn global_fixed_point(fixed_point: Option<[f64; 2]>, shape: &Outline) -> Point {
    let [x, y] = normalize_fixed_point(fixed_point);
    rotate(
        [shape.x + shape.width * x, shape.y + shape.height * y],
        shape.center(),
        shape.angle,
    )
}

/// `calculateFixedPointForNonElbowArrowBinding`: where on the element the arrow's end, or
/// `focus`, is, as ratios of its size.
fn fixed_point_for(arrow: &Element, shape: &Outline, end: End, focus: Option<Point>) -> [f64; 2] {
    let edge = focus.unwrap_or_else(|| linear::global_point(arrow, end.point_index(0)));
    let [x, y] = rotate(edge, shape.center(), -shape.angle);
    if shape.width < MIN_BINDABLE_SIZE || shape.height < MIN_BINDABLE_SIZE {
        return normalize_fixed_point(Some([CENTER_RATIO, CENTER_RATIO]));
    }
    let floor = shape.gap();
    normalize_fixed_point(Some([
        (x - shape.x) / shape.width.max(floor),
        (y - shape.y) / shape.height.max(floor),
    ]))
}

/// `bindBindingElement` for an arrow that is not elbowed: binds its end where it is now.
pub fn bind(elements: &mut Elements, arrow_id: &str, bindable_id: &str, mode: &str, end: End) {
    let (Some(arrow), Some(shape)) = (
        elements.get(arrow_id),
        elements.get(bindable_id).map(Element::shape),
    ) else {
        return;
    };
    let binding = Binding {
        element_id: bindable_id.to_owned(),
        mode: mode.to_owned(),
        fixed_point: Some(fixed_point_for(arrow, &shape, end, None)),
    };
    if let Some(arrow) = elements.get_mut(arrow_id) {
        arrow.set_binding(end, Some(&binding));
    }
    if let Some(bindable) = elements.get_mut(bindable_id) {
        bindable.push_bound_arrow(arrow_id);
    }
}

/// `unbindBindingElement`: the id the end was bound to.
pub fn unbind(elements: &mut Elements, arrow_id: &str, end: End) -> Option<String> {
    let arrow = elements.get(arrow_id)?;
    let binding = arrow.binding(end)?;
    let shared = arrow
        .binding(end.other())
        .is_some_and(|other| other.element_id == binding.element_id);
    if !shared && let Some(bound) = elements.get_mut(&binding.element_id) {
        bound.remove_bound(arrow_id);
    }
    elements.get_mut(arrow_id)?.set_binding(end, None);
    Some(binding.element_id)
}

fn bound_outline(elements: &Elements, arrow: &Element, end: End) -> Option<Outline> {
    arrow
        .binding(end)
        .and_then(|binding| elements.get(&binding.element_id))
        .and_then(Element::outline)
}

/// `isEndBoundBeyondBindingArea`: whether the end is bound to an element it could not be bound to
/// from where it is.
pub fn beyond_binding_area(elements: &Elements, arrow: &Element, end: End) -> bool {
    bound_outline(elements, arrow, end).is_some_and(|shape| {
        !shape.in_binding_area(linear::global_point(arrow, end.point_index(0)))
    })
}

/// `getBoundEndExtension`: where the end, extended along its segment, meets what it is bound to.
pub fn end_extension(elements: &Elements, arrow: &Element, end: End) -> Option<Point> {
    let shape = bound_outline(elements, arrow, end)?;
    if arrow.points().len() < 2 {
        return None;
    }
    let tip = linear::global_point(arrow, end.point_index(0));
    let adjacent = linear::global_point(arrow, end.point_index(1));
    let length = distance(adjacent, tip);
    if length < PRECISION {
        return None;
    }
    let reach = scale(
        normalize(vector_from(tip, adjacent)),
        length.max(MIN_BOUND_END_EXTENSION),
    );
    closest(
        shape.intersect([tip, translate(tip, reach)], shape.gap()),
        tip,
    )
}

fn closest(points: Vec<Point>, to: Point) -> Option<Point> {
    points
        .into_iter()
        .min_by(|a, b| distance_sq(*a, to).total_cmp(&distance_sq(*b, to)))
}

/// JavaScript's `a || b` for numbers.
fn or_nonzero(value: f64, fallback: f64) -> f64 {
    match value == 0.0 || value.is_nan() {
        true => fallback,
        false => value,
    }
}

/// `updateBoundPoint`: where the bound end goes on the outline of what it is bound to, in the
/// arrow's own coordinates.
fn bound_point(
    elements: &Elements,
    arrow: &Element,
    end: End,
    binding: &Binding,
    bindable: &Element,
) -> Option<Point> {
    let points = arrow.points();
    if (binding.element_id != bindable.id() && points.len() > 2)
        || points
            .last()
            .is_none_or(|&last| points_equal(last, [0.0, 0.0]))
    {
        return None;
    }
    let shape = bindable.shape();
    let local = |point: Point| Some(linear::local_point(arrow, point));
    let focus = global_fixed_point(binding.fixed_point, &shape);
    if binding.mode == INSIDE {
        return local(focus);
    }
    let other = arrow.binding(end.other()).and_then(|other| {
        let shape = elements.get(&other.element_id)?.shape();
        Some((global_fixed_point(other.fixed_point, &shape), shape))
    });
    let other_arrow_point = linear::global_point(arrow, end.point_index(1));
    let other_focus_or_point = match (points.len(), &other) {
        (2, Some((other_focus, _))) => *other_focus,
        _ => other_arrow_point,
    };
    let intersector = [focus, other_focus_or_point];
    let other_outline_point = other.as_ref().and_then(|(_, other_shape)| {
        closest(other_shape.intersect(intersector, other_shape.gap()), focus)
    });
    let outline_point = closest(
        shape.intersect(intersector, shape.gap()),
        other_focus_or_point,
    );
    let has_head = |end: End| arrow.arrowhead(end).is_some();
    let resolved = match (!has_head(End::Start) && !has_head(End::End)) || has_head(end) {
        true => focus,
        false => outline_point.unwrap_or(focus),
    };
    if let (Some((_, other_shape)), Some(outline)) = (&other, outline_point)
        && other_shape.area() < shape.area() * 2.0
        && other_shape.hit(outline, other_shape.gap())
    {
        return local(resolved);
    }
    let other_target = match &other {
        Some((other_focus, _)) => other_outline_point.unwrap_or(*other_focus),
        None => other_arrow_point,
    };
    let too_short = distance(other_target, outline_point.unwrap_or(focus)) <= BASE_ARROW_MIN_LENGTH;
    if other.is_none() {
        return local(match too_short {
            true => focus,
            false => outline_point.unwrap_or(focus),
        });
    }
    let target = match too_short {
        true => resolved,
        false => outline_point.unwrap_or(focus),
    };
    local([
        or_nonzero(target[0], focus[0]),
        or_nonzero(target[1], focus[1]),
    ])
}

/// `updateBoundArrow`: places both bound ends on what they are bound to and rewraps the label.
/// When `bound_element_moved` and both ends are bound to one element, the middle points move with
/// it.
pub fn update_bound_arrow(
    elements: &mut Elements,
    metrics: &Metrics,
    arrow_id: &str,
    bound_element_moved: bool,
) -> Result<(), DrawingError> {
    let Some(mut arrow) = elements.get(arrow_id).cloned() else {
        return Ok(());
    };
    if arrow.is_elbow() {
        return Err(DrawingError::Unsupported(ELBOW_ARROWS.to_owned()));
    }
    let bound_id = |end: End| {
        arrow
            .binding(end)
            .and_then(|binding| elements.get(&binding.element_id))
            .map(|element| element.id().to_owned())
    };
    let start = bound_id(End::Start);
    let move_midpoints = bound_element_moved && start.is_some() && start == bound_id(End::End);
    let last = arrow.points().len().saturating_sub(1);
    let updates: Vec<(usize, Point)> = End::BOTH
        .into_iter()
        .filter_map(|end| {
            let binding = arrow.binding(end)?;
            let bindable = elements
                .get(&binding.element_id)
                .filter(|element| element.outline().is_some())?;
            let point = bound_point(elements, &arrow, end, &binding, bindable)?;
            Some((if end == End::Start { 0 } else { last }, point))
        })
        .collect();
    linear::move_points(&mut arrow, &updates, move_midpoints);
    let labeled = arrow
        .bound_text_id()
        .is_some_and(|id| elements.contains(&id));
    elements.put(arrow);
    if labeled {
        text::fit_label(elements, metrics, arrow_id)?;
    }
    Ok(())
}

/// `updateBoundElements`: re-places every arrow bound to the element after it changed.
pub fn update_bound_elements(
    elements: &mut Elements,
    metrics: &Metrics,
    changed_id: &str,
) -> Result<(), DrawingError> {
    let Some(changed) = elements
        .get(changed_id)
        .filter(|element| element.outline().is_some())
    else {
        return Ok(());
    };
    for (id, _) in changed.bound_elements() {
        let bound_here = elements.get(&id).is_some_and(|element| {
            element.is_arrow()
                && End::BOTH.into_iter().any(|end| {
                    element
                        .binding(end)
                        .is_some_and(|binding| binding.element_id == changed_id)
                })
        });
        if bound_here {
            update_bound_arrow(elements, metrics, &id, true)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(Some([0.5, 0.5]) => [OFF_CENTER, OFF_CENTER]; "center_moves_off_it")]
    #[test_case(Some([1.0, 0.5]) => [1.0, OFF_CENTER]; "one_axis")]
    #[test_case(Some([20.0, -20.0]) => [FIXED_POINT_BOUND, -FIXED_POINT_BOUND]; "clamped")]
    #[test_case(Some([f64::NAN, 0.2]) => [OFF_CENTER, OFF_CENTER]; "not_finite")]
    #[test_case(None => [OFF_CENTER, OFF_CENTER]; "missing")]
    fn fixed_points_normalize_as_excalidraw_does(point: Option<[f64; 2]>) -> [f64; 2] {
        normalize_fixed_point(point)
    }
}
