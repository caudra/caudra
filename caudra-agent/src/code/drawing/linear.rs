//! Lines and arrows along their paths, ported from `LinearElementEditor` and `utils.ts` at the
//! pinned version: their points in scene coordinates, the segments and curves of their paths, the
//! point at a path parameter and back, where their labels sit, and moving their points.

use super::element::{Element, size_of};
use super::geometry::{
    Bounds, Curve, Point, Segment, bezier, bounds_union, catmull_rom, center_of, clamp,
    curve_bounds, curve_closest_parameter, curve_length, curve_length_at, curve_point_at_length,
    distance, rotate, segment_closest_parameter, segment_point_at,
};

const ARROW_ARROWHEAD_SIZE: f64 = 25.0;
const DIAMOND_ARROWHEAD_SIZE: f64 = 12.0;
const CROWFOOT_ARROWHEAD_SIZE: f64 = 15.0;
const CARDINALITY_MARKER_SIZE: f64 = 20.0;
const DEFAULT_ARROWHEAD_SIZE: f64 = 15.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum PathSegment {
    Line(Segment),
    Curve(Curve),
}

impl PathSegment {
    fn length(self) -> f64 {
        match self {
            Self::Line([start, end]) => distance(start, end),
            Self::Curve(curve) => curve_length(curve),
        }
    }

    /// `pathSegmentClosestParameter`.
    fn closest(self, point: Point) -> (f64, f64) {
        match self {
            Self::Line(segment) => {
                let t = segment_closest_parameter(point, segment);
                (t, distance(point, segment_point_at(segment, t)))
            }
            Self::Curve(curve) => {
                let t = curve_closest_parameter(curve, point);
                (t, distance(point, bezier(curve, t)))
            }
        }
    }

    fn length_at(self, t: f64, length: f64) -> f64 {
        match self {
            Self::Line(_) => t * length,
            Self::Curve(curve) => curve_length_at(curve, t),
        }
    }

    fn point_at_length(self, fraction: f64, length: f64) -> Point {
        match self {
            Self::Line(segment) => segment_point_at(segment, fraction),
            Self::Curve(curve) => curve_point_at_length(curve, fraction, length),
        }
    }
}

struct PathMetrics {
    segments: Vec<PathSegment>,
    lengths: Vec<f64>,
    prefix_sums: Vec<f64>,
    total: f64,
}

/// `getElementAbsoluteCoords` with no shape cached: the box around the points.
fn absolute_coords(element: &Element) -> Bounds {
    let points = element.points();
    let (x, y) = (element.x(), element.y());
    let [min_x, min_y, max_x, max_y] = points.iter().fold(
        [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ],
        |[min_x, min_y, max_x, max_y], &[px, py]| {
            [min_x.min(px), min_y.min(py), max_x.max(px), max_y.max(py)]
        },
    );
    [min_x + x, min_y + y, max_x + x, max_y + y]
}

fn center(element: &Element) -> Point {
    let [x1, y1, x2, y2] = absolute_coords(element);
    [(x1 + x2) / 2.0, (y1 + y2) / 2.0]
}

/// `getPointGlobalCoordinates`.
fn global_coordinates(element: &Element, [px, py]: Point) -> Point {
    rotate(
        [element.x() + px, element.y() + py],
        center(element),
        element.angle(),
    )
}

/// `getPointAtIndexGlobalCoordinates`, counting back from the end for a negative index.
pub fn global_point(element: &Element, index: isize) -> Point {
    let points = element.points();
    let position = match index < 0 {
        true => points.len().checked_sub(index.unsigned_abs()),
        false => Some(index.unsigned_abs()),
    };
    let local = position.and_then(|position| points.get(position).copied());
    global_coordinates(element, local.unwrap_or([0.0, 0.0]))
}

/// `createPointAt` and `pointFromAbsoluteCoords`: a scene point in the element's own coordinates.
pub fn local_point(element: &Element, point: Point) -> Point {
    if element.is_elbow() {
        return [point[0] - element.x(), point[1] - element.y()];
    }
    let [x, y] = rotate(point, center(element), -element.angle());
    [x - element.x(), y - element.y()]
}

/// `getLinearElementPathSegments`: the path as `generateLinearCollisionShape` draws it.
fn path_segments(element: &Element) -> Vec<PathSegment> {
    let (x, y) = (element.x(), element.y());
    let mut points = element.points();
    if element.is_elbow() {
        let global = |[px, py]: Point| [x + px, y + py];
        return points
            .windows(2)
            .map(|pair| PathSegment::Line([global(pair[0]), global(pair[1])]))
            .collect();
    }
    if points.is_empty() {
        points.push([0.0, 0.0]);
    }
    let center = center(element);
    let angle = element.angle();
    let placed = |[px, py]: Point| {
        let [gx, gy] = rotate([x + px, y + py], center, angle);
        [x + (gx - x), y + (gy - y)]
    };
    match element.is_round() {
        true => catmull_rom(&points)
            .into_iter()
            .map(|curve| PathSegment::Curve(curve.map(placed)))
            .collect(),
        false => points
            .windows(2)
            .map(|pair| PathSegment::Line([placed(pair[0]), placed(pair[1])]))
            .collect(),
    }
}

fn path_metrics(element: &Element) -> PathMetrics {
    let segments = path_segments(element);
    let lengths: Vec<f64> = segments.iter().map(|segment| segment.length()).collect();
    let mut prefix_sums = Vec::with_capacity(lengths.len() + 1);
    prefix_sums.push(0.0);
    for (index, length) in lengths.iter().enumerate() {
        prefix_sums.push(prefix_sums[index] + length);
    }
    let total = prefix_sums[lengths.len()];
    PathMetrics {
        segments,
        lengths,
        prefix_sums,
        total,
    }
}

/// The box around the path as drawn, without the jitter its rough drawing adds.
pub fn path_bounds(element: &Element) -> Bounds {
    let origin = [element.x(), element.y(), element.x(), element.y()];
    path_segments(element)
        .into_iter()
        .map(|segment| match segment {
            PathSegment::Line([a, b]) => [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[0].max(b[0]),
                a[1].max(b[1]),
            ],
            PathSegment::Curve(curve) => curve_bounds(curve),
        })
        .reduce(bounds_union)
        .unwrap_or(origin)
}

/// `getPathLength`.
pub fn path_length(element: &Element) -> f64 {
    path_metrics(element).total
}

/// `getPathParameterAtPoint`: how far along the path (0 to 1) its point closest to `point` is.
pub fn parameter_at(element: &Element, point: Point) -> Option<f64> {
    let metrics = path_metrics(element);
    if metrics.segments.is_empty() || metrics.total == 0.0 {
        return None;
    }
    let mut best = (f64::INFINITY, 0, 0.0);
    for (index, segment) in metrics.segments.iter().enumerate() {
        let (t, distance) = segment.closest(point);
        if distance < best.0 {
            best = (distance, index, t);
        }
    }
    let (_, index, t) = best;
    let within = metrics.segments[index].length_at(t, metrics.lengths[index]);
    Some(clamp(
        (metrics.prefix_sums[index] + within) / metrics.total,
        0.0,
        1.0,
    ))
}

/// `getPointAtPathParameter`.
pub fn point_at(element: &Element, parameter: f64) -> Option<Point> {
    if !parameter.is_finite() {
        return None;
    }
    let metrics = path_metrics(element);
    let last = metrics.segments.len().checked_sub(1)?;
    let target = clamp(parameter, 0.0, 1.0) * metrics.total;
    let index = (0..=last)
        .find(|&index| target <= metrics.prefix_sums[index + 1])
        .unwrap_or(last);
    let length = metrics.lengths[index];
    let fraction = match length == 0.0 {
        true => 0.0,
        false => clamp((target - metrics.prefix_sums[index]) / length, 0.0, 1.0),
    };
    Some(metrics.segments[index].point_at_length(fraction, length))
}

/// `getBoundTextElementCenter`: the middle point, or the middle of the middle segment.
fn label_center(element: &Element) -> Point {
    let points = element.points();
    if points.len() % 2 == 1 {
        return global_coordinates(element, points[points.len() / 2]);
    }
    let index = points.len() / 2;
    if element.is_elbow() {
        let [px, py] = center_of(points[index - 1], points[index]);
        return [element.x() + px, element.y() + py];
    }
    match path_segments(element)[index - 1] {
        PathSegment::Line([start, end]) => center_of(start, end),
        PathSegment::Curve(curve) => curve_point_at_length(curve, 0.5, curve_length(curve)),
    }
}

/// `getBoundTextElementPosition`: where an arrow's label is drawn, at its `labelPosition`.
pub fn label_position(arrow: &Element, label: &Element) -> Point {
    if arrow.points().len() < 2 {
        return [label.x(), label.y()];
    }
    let half = [label.width() / 2.0, label.height() / 2.0];
    let at = arrow
        .is_arrow()
        .then(|| label.label_position())
        .flatten()
        .and_then(|parameter| point_at(arrow, parameter))
        .unwrap_or_else(|| label_center(arrow));
    [at[0] - half[0], at[1] - half[1]]
}

/// `LinearElementEditor.movePoints` for lines and arrows that are not elbowed: the points at
/// `updates` moved there, keeping the first point at the origin by moving the element instead.
pub fn move_points(
    element: &mut Element,
    updates: &[(usize, Point)],
    move_midpoints_with_element: bool,
) {
    let points = element.points();
    let Some(last) = points.len().checked_sub(1) else {
        return;
    };
    let update = |index: usize| {
        updates
            .iter()
            .find(|(at, _)| *at == index)
            .map(|&(_, point)| point)
    };
    let origin = update(0).unwrap_or([0.0, 0.0]);
    let next: Vec<Point> = points
        .iter()
        .enumerate()
        .map(|(index, &point)| {
            let current = update(index).unwrap_or(point);
            match move_midpoints_with_element
                && index != 0
                && index != last
                && update(index).is_none()
            {
                true => current,
                false => [current[0] - origin[0], current[1] - origin[1]],
            }
        })
        .collect();
    let previous_center = points_center(element, &points);
    let next_center = points_center(element, &next);
    let shift = [
        previous_center[0] - next_center[0],
        previous_center[1] - next_center[1],
    ];
    let [dx, dy] = rotate(origin, shift, element.angle());
    let (x, y) = (element.x(), element.y());
    element.set_points(&next);
    element.set_num("x", x + dx);
    element.set_num("y", y + dy);
}

/// The center of `getElementPointsCoords`, from the points themselves rather than their rough
/// drawing.
fn points_center(element: &Element, points: &[Point]) -> Point {
    let [width, height] = size_of(points);
    let min = |axis: usize| {
        points
            .iter()
            .map(|point| point[axis])
            .fold(f64::INFINITY, f64::min)
    };
    [
        element.x() + min(0) + width / 2.0,
        element.y() + min(1) + height / 2.0,
    ]
}

/// `getArrowheadSize`.
pub fn arrowhead_size(arrowhead: &str) -> f64 {
    match arrowhead {
        "arrow" => ARROW_ARROWHEAD_SIZE,
        "diamond" | "diamond_outline" => DIAMOND_ARROWHEAD_SIZE,
        "cardinality_many" | "cardinality_one_or_many" | "cardinality_zero_or_many" => {
            CROWFOOT_ARROWHEAD_SIZE
        }
        "cardinality_one" | "cardinality_exactly_one" | "cardinality_zero_or_one" => {
            CARDINALITY_MARKER_SIZE
        }
        _ => DEFAULT_ARROWHEAD_SIZE,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    fn arrow(points: serde_json::Value, round: bool) -> Element {
        let roundness = match round {
            true => json!({ "type": 2 }),
            false => serde_json::Value::Null,
        };
        Element::from_map(
            json!({ "type": "arrow", "x": 10, "y": 20, "angle": 0, "points": points, "roundness": roundness })
                .as_object()
                .cloned()
                .unwrap(),
        )
    }

    #[test_case(0.0 => Some([10.0, 20.0]); "start")]
    #[test_case(0.25 => Some([110.0, 20.0]); "along_the_first_segment")]
    #[test_case(0.5 => Some([210.0, 20.0]); "the_corner")]
    #[test_case(0.75 => Some([210.0, 120.0]); "along_the_second_segment")]
    #[test_case(2.0 => Some([210.0, 220.0]); "clamped_to_the_end")]
    fn points_along_a_sharp_path(parameter: f64) -> Option<Point> {
        point_at(
            &arrow(json!([[0, 0], [200, 0], [200, 200]]), false),
            parameter,
        )
    }

    #[test]
    fn parameter_and_point_invert_each_other() {
        let element = arrow(json!([[0, 0], [150, -80], [300, 0]]), true);
        let point = point_at(&element, 0.3).unwrap();
        let parameter = parameter_at(&element, point).unwrap();
        assert!((parameter - 0.3).abs() < 1e-3, "{parameter}");
    }

    #[test]
    fn moving_the_first_point_moves_the_element() {
        let mut element = arrow(json!([[0, 0], [100, 0]]), false);
        move_points(&mut element, &[(0, [10.0, 5.0])], false);
        assert_eq!(element.points(), vec![[0.0, 0.0], [90.0, -5.0]]);
        assert_eq!([element.x(), element.y()], [20.0, 25.0]);
    }
}
