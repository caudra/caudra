//! Plane geometry ported from `@excalidraw/math` at the pinned version, operation for operation, so
//! the module places arrows and labels where the editor does, down to floating point.

pub type Point = [f64; 2];
pub type Vector = [f64; 2];
pub type Segment = [Point; 2];
pub type Curve = [Point; 4];
/// `[min x, min y, max x, max y]`.
pub type Bounds = [f64; 4];

/// The tolerance `@excalidraw/math` compares points and on-segment tests with.
pub const PRECISION: f64 = 10e-5;
const INTERSECTION_GUESSES: [f64; 3] = [0.5, 0.2, 0.8];
const INTERSECTION_TOLERANCE: f64 = 1e-2;
const INTERSECTION_ITERATIONS: usize = 4;
const SINGULAR_JACOBIAN: f64 = 1e-12;
const CLOSEST_STEPS: u32 = 30;
const CLOSEST_TOLERANCE: f64 = 1e-3;
const OFFSET_STEPS: u32 = 50;
const CATMULL_ROM_TENSION: f64 = 0.5;
const LENGTH_SEARCH_ITERATIONS: usize = 20;
const LENGTH_SEARCH_TOLERANCE: f64 = 0.0001;
const ELLIPSE_START: f64 = 0.707;
const ELLIPSE_ITERATIONS: usize = 3;
const GAUSS_ABSCISSAE: [f64; 24] = [
    -0.06405689286260563,
    0.06405689286260563,
    -0.1911188674736163,
    0.1911188674736163,
    -0.3150426796961634,
    0.3150426796961634,
    -0.4337935076260451,
    0.4337935076260451,
    -0.5454214713888396,
    0.5454214713888396,
    -0.6480936519369755,
    0.6480936519369755,
    -0.7401241915785544,
    0.7401241915785544,
    -0.820001985973903,
    0.820001985973903,
    -0.8864155270044011,
    0.8864155270044011,
    -0.9382745520027328,
    0.9382745520027328,
    -0.9747285559713095,
    0.9747285559713095,
    -0.9951872199970213,
    0.9951872199970213,
];
const GAUSS_WEIGHTS: [f64; 24] = [
    0.12793819534675216,
    0.12793819534675216,
    0.1258374563468283,
    0.1258374563468283,
    0.12167047292780339,
    0.12167047292780339,
    0.1155056680537256,
    0.1155056680537256,
    0.10744427011596563,
    0.10744427011596563,
    0.09761865210411388,
    0.09761865210411388,
    0.08619016153195327,
    0.08619016153195327,
    0.0733464814110803,
    0.0733464814110803,
    0.05929858491543678,
    0.05929858491543678,
    0.04427743881741981,
    0.04427743881741981,
    0.028531388628933663,
    0.028531388628933663,
    0.0123412297999872,
    0.0123412297999872,
];

/// JavaScript's `Math.round`: halves round up, toward positive infinity.
pub fn js_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    }
}

/// `clamp` from `@excalidraw/math`: `Math.min(Math.max(value, min), max)`.
pub fn clamp(value: f64, min: f64, max: f64) -> f64 {
    value.max(min).min(max)
}

pub fn rotate(point: Point, center: Point, angle: f64) -> Point {
    if angle == 0.0 || angle.is_nan() {
        return point;
    }
    let [x, y] = point;
    let [cx, cy] = center;
    [
        (x - cx) * angle.cos() - (y - cy) * angle.sin() + cx,
        (x - cx) * angle.sin() + (y - cy) * angle.cos() + cy,
    ]
}

pub fn distance(a: Point, b: Point) -> f64 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

pub fn distance_sq(a: Point, b: Point) -> f64 {
    let x = b[0] - a[0];
    let y = b[1] - a[1];
    x * x + y * y
}

pub fn points_equal(a: Point, b: Point) -> bool {
    (a[0] - b[0]).abs() < PRECISION && (a[1] - b[1]).abs() < PRECISION
}

pub fn vector_from(point: Point, origin: Point) -> Vector {
    [point[0] - origin[0], point[1] - origin[1]]
}

pub fn normalize(vector: Vector) -> Vector {
    let magnitude = (vector[0] * vector[0] + vector[1] * vector[1]).sqrt();
    match magnitude == 0.0 {
        true => [0.0, 0.0],
        false => [vector[0] / magnitude, vector[1] / magnitude],
    }
}

pub fn scale(vector: Vector, factor: f64) -> Vector {
    [vector[0] * factor, vector[1] * factor]
}

pub fn translate(point: Point, vector: Vector) -> Point {
    [point[0] + vector[0], point[1] + vector[1]]
}

pub fn center_of(a: Point, b: Point) -> Point {
    [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]
}

/// Whether the bounds overlap, not counting bounds that only touch.
pub fn bounds_intersect(a: Bounds, b: Bounds) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

pub fn bounds_center(bounds: Bounds) -> Point {
    [
        bounds[0] + (bounds[2] - bounds[0]) / 2.0,
        bounds[1] + (bounds[3] - bounds[1]) / 2.0,
    ]
}

pub fn bounds_union(a: Bounds, b: Bounds) -> Bounds {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

pub fn within_bounds(point: Point, bounds: Bounds) -> bool {
    point[0] >= bounds[0] && point[0] <= bounds[2] && point[1] >= bounds[1] && point[1] <= bounds[3]
}

pub fn segment_bounds(segment: Segment, padding: f64) -> Bounds {
    let [[x1, y1], [x2, y2]] = segment;
    [
        (x1 - padding).min(x2 - padding),
        (y1 - padding).min(y2 - padding),
        (x1 + padding).max(x2 + padding),
        (y1 + padding).max(y2 + padding),
    ]
}

fn lines_intersect_at(a: Segment, b: Segment) -> Option<Point> {
    let a1 = a[1][1] - a[0][1];
    let b1 = a[0][0] - a[1][0];
    let a2 = b[1][1] - b[0][1];
    let b2 = b[0][0] - b[1][0];
    let determinant = a1 * b2 - a2 * b1;
    (determinant != 0.0).then(|| {
        let c1 = a1 * a[0][0] + b1 * a[0][1];
        let c2 = a2 * b[0][0] + b2 * b[0][1];
        [
            (c1 * b2 - c2 * b1) / determinant,
            (a1 * c2 - a2 * c1) / determinant,
        ]
    })
}

pub fn segment_closest_parameter(point: Point, segment: Segment) -> f64 {
    let [x, y] = point;
    let [[x1, y1], [x2, y2]] = segment;
    let (a, b, c, d) = (x - x1, y - y1, x2 - x1, y2 - y1);
    let length_sq = c * c + d * d;
    let parameter = match length_sq != 0.0 {
        true => (a * c + b * d) / length_sq,
        false => 0.0,
    };
    clamp(parameter, 0.0, 1.0)
}

pub fn segment_point_at(segment: Segment, t: f64) -> Point {
    let [[x1, y1], [x2, y2]] = segment;
    [x1 + t * (x2 - x1), y1 + t * (y2 - y1)]
}

pub fn distance_to_segment(point: Point, segment: Segment) -> f64 {
    distance(
        point,
        segment_point_at(segment, segment_closest_parameter(point, segment)),
    )
}

fn on_segment(point: Point, segment: Segment) -> bool {
    let distance = distance_to_segment(point, segment);
    distance == 0.0 || distance < PRECISION
}

/// `lineSegmentIntersectionPoints`: where two segments cross, within [`PRECISION`] of both.
pub fn segment_intersection(a: Segment, b: Segment) -> Option<Point> {
    lines_intersect_at(a, b)
        .filter(|&candidate| on_segment(candidate, b) && on_segment(candidate, a))
}

pub fn bezier(curve: Curve, t: f64) -> Point {
    let axis = |axis: usize| {
        (1.0 - t).powi(3) * curve[0][axis]
            + 3.0 * (1.0 - t).powi(2) * t * curve[1][axis]
            + 3.0 * (1.0 - t) * t.powi(2) * curve[2][axis]
            + t.powi(3) * curve[3][axis]
    };
    [axis(0), axis(1)]
}

fn tangent(curve: Curve, t: f64) -> Vector {
    let [p0, p1, p2, p3] = curve;
    let axis = |axis: usize| {
        -3.0 * (1.0 - t) * (1.0 - t) * p0[axis] + 3.0 * (1.0 - t) * (1.0 - t) * p1[axis]
            - 6.0 * t * (1.0 - t) * p1[axis]
            - 3.0 * t * t * p2[axis]
            + 6.0 * t * (1.0 - t) * p2[axis]
            + 3.0 * t * t * p3[axis]
    };
    [axis(0), axis(1)]
}

/// Newton's method on the curve and segment parameters, as `solveWithAnalyticalJacobian` does.
fn solve_intersection(curve: Curve, segment: Segment, start: f64) -> Option<(f64, f64)> {
    let (mut t, mut s) = (start, 0.0);
    for _ in 0..INTERSECTION_ITERATIONS {
        let bt = 1.0 - t;
        let bt2 = bt * bt;
        let bt3 = bt2 * bt;
        let t2 = t * t;
        let t3 = t2 * t;
        let point = |axis: usize| {
            bt3 * curve[0][axis]
                + 3.0 * bt2 * t * curve[1][axis]
                + 3.0 * bt * t2 * curve[2][axis]
                + t3 * curve[3][axis]
        };
        let line = |axis: usize| segment[0][axis] + s * (segment[1][axis] - segment[0][axis]);
        let fx = point(0) - line(0);
        let fy = point(1) - line(1);
        if fx.abs() + fy.abs() < INTERSECTION_TOLERANCE {
            return Some((t, s));
        }
        let derivative = |axis: usize| {
            -3.0 * bt2 * curve[0][axis] + 3.0 * bt2 * curve[1][axis]
                - 6.0 * bt * t * curve[1][axis]
                - 3.0 * t2 * curve[2][axis]
                + 6.0 * bt * t * curve[2][axis]
                + 3.0 * t2 * curve[3][axis]
        };
        let (dfx_dt, dfy_dt) = (derivative(0), derivative(1));
        let dfx_ds = -(segment[1][0] - segment[0][0]);
        let dfy_ds = -(segment[1][1] - segment[0][1]);
        let determinant = dfx_dt * dfy_ds - dfx_ds * dfy_dt;
        if determinant.abs() < SINGULAR_JACOBIAN {
            return None;
        }
        let inverse = 1.0 / determinant;
        t += inverse * (dfy_ds * -fx - dfx_ds * -fy);
        s += inverse * (-dfy_dt * -fx + dfx_dt * -fy);
    }
    None
}

/// `curveIntersectLineSegment`: the first crossing Newton's method finds from three guesses.
pub fn curve_intersection(curve: Curve, segment: Segment) -> Option<Point> {
    INTERSECTION_GUESSES.iter().find_map(|&start| {
        solve_intersection(curve, segment, start)
            .filter(|&(t, s)| (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&s))
            .map(|(t, _)| bezier(curve, t))
    })
}

pub fn curve_closest_parameter(curve: Curve, point: Point) -> f64 {
    let distance_at = |t: f64| distance(point, bezier(curve, t));
    let mut closest_step = 0;
    let mut min = f64::INFINITY;
    for step in 0..=CLOSEST_STEPS {
        let distance = distance_at(f64::from(step) / f64::from(CLOSEST_STEPS));
        if distance < min {
            min = distance;
            closest_step = step;
        }
    }
    let steps = f64::from(CLOSEST_STEPS);
    let mut low = ((f64::from(closest_step) - 1.0) / steps).max(0.0);
    let mut high = ((f64::from(closest_step) + 1.0) / steps).min(1.0);
    let mut middle = None;
    while high - low > CLOSEST_TOLERANCE {
        let k = (high + low) / 2.0;
        match distance_at(k - CLOSEST_TOLERANCE) < distance_at(k + CLOSEST_TOLERANCE) {
            true => high = k,
            false => low = k,
        }
        middle = Some(k);
    }
    middle.unwrap_or(f64::from(closest_step) / steps)
}

pub fn curve_distance(curve: Curve, point: Point) -> f64 {
    distance(point, bezier(curve, curve_closest_parameter(curve, point)))
}

fn tangent_magnitude(curve: Curve, t: f64) -> f64 {
    let [x, y] = tangent(curve, t);
    (x * x + y * y).sqrt()
}

pub fn curve_length(curve: Curve) -> f64 {
    let half = 0.5;
    let sum = GAUSS_ABSCISSAE
        .iter()
        .zip(GAUSS_WEIGHTS)
        .fold(0.0, |sum, (&abscissa, weight)| {
            sum + weight * tangent_magnitude(curve, half * abscissa + half)
        });
    half * sum
}

pub fn curve_length_at(curve: Curve, t: f64) -> f64 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return curve_length(curve);
    }
    let half = t / 2.0;
    let sum = GAUSS_ABSCISSAE
        .iter()
        .zip(GAUSS_WEIGHTS)
        .fold(0.0, |sum, (&abscissa, weight)| {
            sum + weight * tangent_magnitude(curve, half * abscissa + half)
        });
    half * sum
}

pub fn curve_point_at_length(curve: Curve, fraction: f64, total: f64) -> Point {
    if fraction <= 0.0 {
        return bezier(curve, 0.0);
    }
    if fraction >= 1.0 {
        return bezier(curve, 1.0);
    }
    let target = total * fraction;
    let tolerance = total * LENGTH_SEARCH_TOLERANCE;
    let (mut low, mut high, mut t) = (0.0, 1.0, fraction);
    for _ in 0..LENGTH_SEARCH_ITERATIONS {
        let length = curve_length_at(curve, t);
        if (length - target).abs() < tolerance {
            break;
        }
        match length < target {
            true => low = t,
            false => high = t,
        }
        t = (low + high) / 2.0;
    }
    bezier(curve, t)
}

/// `curveCatmullRomCubicApproxPoints`: cubic curves through the points.
pub fn catmull_rom(points: &[Point]) -> Vec<Curve> {
    let last = points.len().saturating_sub(1);
    (0..last)
        .map(|index| {
            let p0 = points[index.saturating_sub(1)];
            let p1 = points[index];
            let p2 = points[(index + 1).min(last)];
            let p3 = points[(index + 2).min(last)];
            let tangent1 = [
                (p2[0] - p0[0]) * CATMULL_ROM_TENSION,
                (p2[1] - p0[1]) * CATMULL_ROM_TENSION,
            ];
            let tangent2 = [
                (p3[0] - p1[0]) * CATMULL_ROM_TENSION,
                (p3[1] - p1[1]) * CATMULL_ROM_TENSION,
            ];
            [
                p1,
                [p1[0] + tangent1[0] / 3.0, p1[1] + tangent1[1] / 3.0],
                [p2[0] - tangent2[0] / 3.0, p2[1] - tangent2[1] / 3.0],
                p2,
            ]
        })
        .collect()
}

/// `curveOffsetPoints`: points along the curve, moved `offset` along its normal.
pub fn curve_offset_points(curve: Curve, offset: f64) -> Vec<Point> {
    (0..=OFFSET_STEPS)
        .map(|step| {
            let t = f64::from(step) / f64::from(OFFSET_STEPS);
            let [tx, ty] = normalize(tangent(curve, t));
            translate(bezier(curve, t), scale([ty, -tx], offset))
        })
        .collect()
}

fn bezier_value(t: f64, p0: f64, p1: f64, p2: f64, p3: f64) -> f64 {
    let rest = 1.0 - t;
    rest.powi(3) * p0 + 3.0 * rest.powi(2) * t * p1 + 3.0 * rest * t.powi(2) * p2 + t.powi(3) * p3
}

fn extremes(p0: f64, p1: f64, p2: f64, p3: f64) -> [Option<f64>; 2] {
    let (i, j, k) = (p1 - p0, p2 - p1, p3 - p2);
    let a = 3.0 * i - 6.0 * j + 3.0 * k;
    let b = 6.0 * j - 6.0 * i;
    let c = 3.0 * i;
    let discriminant = b * b - 4.0 * a * c;
    if discriminant < 0.0 || discriminant.is_nan() {
        return [None, None];
    }
    let (t1, t2) = match a == 0.0 {
        true => (-c / b, -c / b),
        false => (
            (-b + discriminant.sqrt()) / (2.0 * a),
            (-b - discriminant.sqrt()) / (2.0 * a),
        ),
    };
    [t1, t2].map(|t| {
        (0.0..=1.0)
            .contains(&t)
            .then(|| bezier_value(t, p0, p1, p2, p3))
    })
}

/// `getCubicBezierCurveBound`.
pub fn curve_bounds(curve: Curve) -> Bounds {
    let [p0, p1, p2, p3] = curve;
    let axis = |axis: usize| {
        extremes(p0[axis], p1[axis], p2[axis], p3[axis])
            .into_iter()
            .flatten()
            .fold(
                (p0[axis].min(p3[axis]), p0[axis].max(p3[axis])),
                |(min, max), value| (min.min(value), max.max(value)),
            )
    };
    let ((min_x, max_x), (min_y, max_y)) = (axis(0), axis(1));
    [min_x, min_y, max_x, max_y]
}

/// `ellipseSegmentInterceptPoints` for the ellipse of half axes `radii` around `center`.
pub fn ellipse_intersections(center: Point, radii: [f64; 2], segment: Segment) -> Vec<Point> {
    let [rx, ry] = radii;
    let direction = vector_from(segment[1], segment[0]);
    let diff = [segment[0][0] - center[0], segment[0][1] - center[1]];
    let scaled_direction = [direction[0] / (rx * rx), direction[1] / (ry * ry)];
    let scaled_diff = [diff[0] / (rx * rx), diff[1] / (ry * ry)];
    let dot = |a: Vector, b: Vector| a[0] * b[0] + a[1] * b[1];
    let a = dot(direction, scaled_direction);
    let b = dot(direction, scaled_diff);
    let c = dot(diff, scaled_diff) - 1.0;
    let discriminant = b * b - a * c;
    let at = |t: f64| {
        [
            segment[0][0] + (segment[1][0] - segment[0][0]) * t,
            segment[0][1] + (segment[1][1] - segment[0][1]) * t,
        ]
    };
    let parameters = match discriminant {
        d if d > 0.0 => vec![(-b - d.sqrt()) / a, (-b + d.sqrt()) / a],
        0.0 => vec![-b / a],
        _ => Vec::new(),
    };
    parameters
        .into_iter()
        .filter(|t| (0.0..=1.0).contains(t))
        .map(at)
        .collect()
}

/// `ellipseDistanceFromPoint`.
pub fn ellipse_distance(point: Point, center: Point, radii: [f64; 2]) -> f64 {
    let [a, b] = radii;
    let translated = [point[0] - center[0], point[1] - center[1]];
    if a == b {
        return (translated[0].hypot(translated[1]) - a).abs();
    }
    let (px, py) = (translated[0].abs(), translated[1].abs());
    let (mut tx, mut ty) = (ELLIPSE_START, ELLIPSE_START);
    for _ in 0..ELLIPSE_ITERATIONS {
        let x = a * tx;
        let y = b * ty;
        let ex = ((a * a - b * b) * tx.powi(3)) / a;
        let ey = ((b * b - a * a) * ty.powi(3)) / b;
        let (rx, ry) = (x - ex, y - ey);
        let (qx, qy) = (px - ex, py - ey);
        let r = ry.hypot(rx);
        let q = qy.hypot(qx);
        if q == 0.0 {
            break;
        }
        tx = 1.0_f64.min(0.0_f64.max(((qx * r) / q + ex) / a));
        ty = 1.0_f64.min(0.0_f64.max(((qy * r) / q + ey) / b));
        let t = ty.hypot(tx);
        tx /= t;
        ty /= t;
    }
    let sign = |value: f64| if value < 0.0 { -1.0 } else { 1.0 };
    distance(
        translated,
        [a * tx * sign(translated[0]), b * ty * sign(translated[1])],
    )
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(2.5 => 3.0; "half_up")]
    #[test_case(-2.5 => -2.0; "negative_half_toward_positive_infinity")]
    #[test_case(0.49999999999999994 => 0.0; "just_below_half")]
    fn js_round_matches_math_round(value: f64) -> f64 {
        js_round(value)
    }

    #[test]
    fn crossing_segments_meet_once() {
        let crossing = segment_intersection([[0.0, 0.0], [10.0, 10.0]], [[0.0, 10.0], [10.0, 0.0]]);
        assert_eq!(crossing, Some([5.0, 5.0]));
    }

    #[test]
    fn a_straight_cubic_is_as_long_as_its_chord() {
        let straight = [[0.0, 0.0], [10.0, 0.0], [20.0, 0.0], [30.0, 0.0]];
        assert!((curve_length(straight) - 30.0).abs() < 1e-9);
        assert!((curve_point_at_length(straight, 0.5, 30.0)[0] - 15.0).abs() < 0.01);
    }

    #[test]
    fn a_circle_is_crossed_on_its_radius() {
        let crossings = ellipse_intersections([0.0, 0.0], [10.0, 10.0], [[-20.0, 0.0], [0.0, 0.0]]);
        assert_eq!(crossings, vec![[-10.0, 0.0]]);
    }
}
