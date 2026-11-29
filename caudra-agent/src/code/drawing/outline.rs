//! The outlines of the shapes arrows bind to, ported from `@excalidraw/element` at the pinned
//! version (`utils.ts`, `collision.ts`, `distance.ts`, `bounds.ts`): where a segment crosses one,
//! how far a point is from it, and whether a point is inside.

use super::geometry::{
    Bounds, Curve, Point, Segment, bounds_center, bounds_intersect, catmull_rom, curve_bounds,
    curve_distance, curve_intersection, curve_offset_points, distance_to_segment, ellipse_distance,
    ellipse_intersections, normalize, points_equal, rotate, scale, segment_bounds,
    segment_intersection, translate, vector_from, within_bounds,
};

const BASE_BINDING_GAP: f64 = 5.0;
/// `maxBindingDistance_simple` at zoom 1.
const BINDING_DISTANCE: f64 = 15.0;
const MIN_PROXIMITY: f64 = 1.0;
const SHARP_RADIUS: f64 = 0.01;
const PROPORTIONAL_RADIUS: f64 = 0.25;
const ADAPTIVE_RADIUS: f64 = 32.0;
const CONTROL_POINT: f64 = 2.0 / 3.0;
const CURVE_BOUNDS_EPSILON: f64 = 1e-6;
/// Shorter than this, the ray `isPointInElement` casts from the center points down instead.
const RAY_MIN_LENGTH: f64 = 0.1;
const RAY_FALLBACK: [f64; 2] = [0.0, 1.0];

/// A shape's `roundness`, by the algorithm its `type` names.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Roundness {
    /// Types 1 (legacy) and 2: a quarter of the shorter side.
    Proportional,
    /// Type 3: a fixed radius, `value` or 32 px, below a cutoff size.
    Adaptive(Option<f64>),
    /// A type this version does not know, drawn sharp.
    Other,
}

/// `getCornerRadius`.
pub fn corner_radius(size: f64, roundness: Option<Roundness>) -> f64 {
    match roundness {
        Some(Roundness::Proportional) => size * PROPORTIONAL_RADIUS,
        Some(Roundness::Adaptive(value)) => {
            let fixed = value.unwrap_or(ADAPTIVE_RADIUS);
            match size <= fixed / PROPORTIONAL_RADIUS {
                true => size * PROPORTIONAL_RADIUS,
                false => fixed,
            }
        }
        Some(Roundness::Other) | None => 0.0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// Rectangles, sticky notes, frames, images, embeds and free text.
    Rectanguloid,
    Diamond,
    Ellipse,
}

/// The outline of an element arrows can bind to.
#[derive(Clone, Copy, Debug)]
pub struct Outline {
    pub form: Form,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub angle: f64,
    pub stroke_width: f64,
    pub roundness: Option<Roundness>,
    /// A rectanguloid's corner radius, which sticky notes size their own way.
    pub radius: f64,
    /// Frames bind only from outside.
    pub frame: bool,
}

impl Outline {
    /// `getBindingGap`: how far off the outline a bound arrow ends.
    pub fn gap(&self) -> f64 {
        BASE_BINDING_GAP + self.stroke_width / 2.0
    }

    pub fn area(&self) -> f64 {
        self.width * self.height
    }

    fn bounds_at(&self, angle: f64) -> Bounds {
        let (x1, y1) = (self.x, self.y);
        let (x2, y2) = (self.x + self.width, self.y + self.height);
        let center = [self.x + self.width / 2.0, self.y + self.height / 2.0];
        let [cx, cy] = center;
        let corners = match self.form {
            Form::Ellipse => {
                let w = (x2 - x1) / 2.0;
                let h = (y2 - y1) / 2.0;
                let (sin, cos) = (angle.sin(), angle.cos());
                let ww = (w * cos).hypot(h * sin);
                let hh = (h * cos).hypot(w * sin);
                return [cx - ww, cy - hh, cx + ww, cy + hh];
            }
            Form::Diamond => [[cx, y1], [cx, y2], [x1, cy], [x2, cy]],
            Form::Rectanguloid => [[x1, y1], [x1, y2], [x2, y2], [x2, y1]],
        };
        let rotated = corners.map(|corner| rotate(corner, center, angle));
        rotated.iter().fold(
            [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            |[min_x, min_y, max_x, max_y], &[x, y]| {
                [min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y)]
            },
        )
    }

    /// `getElementBounds`: the axis-aligned box around the rotated shape.
    pub fn bounds(&self) -> Bounds {
        self.bounds_at(self.angle)
    }

    /// `elementCenterPoint`.
    pub fn center(&self) -> Point {
        bounds_center(self.bounds())
    }

    fn diamond_corners(&self) -> [Curve; 4] {
        let top_x = (self.width / 2.0).floor() + 1.0;
        let right_y = (self.height / 2.0).floor() + 1.0;
        let (vertical, horizontal) = match self.roundness {
            Some(_) => (
                corner_radius(top_x.abs(), self.roundness),
                corner_radius(right_y.abs(), self.roundness),
            ),
            None => (top_x * SHARP_RADIUS, right_y * SHARP_RADIUS),
        };
        let top = [self.x + top_x, self.y];
        let right = [self.x + self.width, self.y + right_y];
        let bottom = [self.x + top_x, self.y + self.height];
        let left = [self.x, self.y + right_y];
        [
            [
                [right[0] - vertical, right[1] - horizontal],
                right,
                right,
                [right[0] - vertical, right[1] + horizontal],
            ],
            [
                [bottom[0] + vertical, bottom[1] - horizontal],
                bottom,
                bottom,
                [bottom[0] - vertical, bottom[1] - horizontal],
            ],
            [
                [left[0] + vertical, left[1] + horizontal],
                left,
                left,
                [left[0] + vertical, left[1] - horizontal],
            ],
            [
                [top[0] - vertical, top[1] + horizontal],
                top,
                top,
                [top[0] + vertical, top[1] + horizontal],
            ],
        ]
    }

    fn rectanguloid_corners(&self) -> [Curve; 4] {
        let radius = match self.radius == 0.0 {
            true => SHARP_RADIUS,
            false => self.radius,
        };
        let [r0, r1] = [
            [self.x, self.y],
            [self.x + self.width, self.y + self.height],
        ];
        let top = [[r0[0] + radius, r0[1]], [r1[0] - radius, r0[1]]];
        let right = [[r1[0], r0[1] + radius], [r1[0], r1[1] - radius]];
        let bottom = [[r0[0] + radius, r1[1]], [r1[0] - radius, r1[1]]];
        let left = [[r0[0], r1[1] - radius], [r0[0], r0[1] + radius]];
        let toward = |from: Point, corner: Point| {
            [
                from[0] + CONTROL_POINT * (corner[0] - from[0]),
                from[1] + CONTROL_POINT * (corner[1] - from[1]),
            ]
        };
        let corner = |from: Point, corner: Point, to: Point| {
            [from, toward(from, corner), toward(to, corner), to]
        };
        [
            corner(left[1], r0, top[0]),
            corner(top[1], [r1[0], r0[1]], right[0]),
            corner(right[1], r1, bottom[1]),
            corner(bottom[0], [r0[0], r1[1]], left[0]),
        ]
    }

    /// `deconstructRectanguloidElement` and `deconstructDiamondElement`: the unrotated sides and
    /// corners, the corners moved `offset` out.
    fn parts(&self, offset: f64) -> (Vec<Segment>, Vec<Curve>) {
        let base = match self.form {
            Form::Diamond => self.diamond_corners(),
            _ => self.rectanguloid_corners(),
        };
        let corners: Vec<Vec<Curve>> = match offset > 0.0 {
            true => base
                .iter()
                .map(|&corner| catmull_rom(&curve_offset_points(corner, offset)))
                .collect(),
            false => base.iter().map(|&corner| vec![corner]).collect(),
        };
        let sides = (0..corners.len())
            .map(|index| {
                let next = &corners[(index + 1) % corners.len()];
                [corners[index][corners[index].len() - 1][3], next[0][0]]
            })
            .collect();
        (sides, corners.into_iter().flatten().collect())
    }

    /// `intersectElementWithLineSegment`: where `segment` crosses the outline moved `offset` out.
    pub fn intersect(&self, segment: Segment, offset: f64) -> Vec<Point> {
        if !bounds_intersect(segment_bounds(segment, offset), self.bounds()) {
            return Vec::new();
        }
        let center = self.center();
        let unrotated = segment.map(|point| rotate(point, center, -self.angle));
        let back = |point: Point| rotate(point, center, self.angle);
        if self.form == Form::Ellipse {
            let radii = [self.width / 2.0 + offset, self.height / 2.0 + offset];
            return ellipse_intersections(center, radii, unrotated)
                .into_iter()
                .map(back)
                .collect();
        }
        let (sides, corners) = self.parts(offset);
        let padded = segment_bounds(unrotated, CURVE_BOUNDS_EPSILON);
        let along_sides = sides
            .into_iter()
            .filter_map(|side| segment_intersection(side, unrotated));
        let along_corners = corners
            .into_iter()
            .filter(|&corner| bounds_intersect(curve_bounds(corner), padded))
            .filter_map(|corner| curve_intersection(corner, unrotated));
        along_sides.chain(along_corners).map(back).collect()
    }

    /// `distanceToElement`: how far the point is from the outline.
    pub fn distance(&self, point: Point) -> f64 {
        let center = self.center();
        let unrotated = rotate(point, center, -self.angle);
        if self.form == Form::Ellipse {
            return ellipse_distance(unrotated, center, [self.width / 2.0, self.height / 2.0]);
        }
        let (sides, corners) = self.parts(0.0);
        let to_sides = sides
            .into_iter()
            .map(|side| distance_to_segment(unrotated, side));
        let to_corners = corners
            .into_iter()
            .map(|corner| curve_distance(corner, unrotated));
        to_sides.chain(to_corners).fold(f64::INFINITY, f64::min)
    }

    /// `isPointInElement`: whether a ray from the point crosses the outline an odd number of times.
    pub fn contains(&self, point: Point) -> bool {
        let [x1, y1, x2, y2] = self.bounds();
        if !within_bounds(point, [x1, y1, x2, y2]) {
            return false;
        }
        let center = [(x1 + x2) / 2.0, (y1 + y2) / 2.0];
        let outward = vector_from(point, center);
        let direction = match outward[0] * outward[0] + outward[1] * outward[1]
            < RAY_MIN_LENGTH * RAY_MIN_LENGTH
        {
            true => RAY_FALLBACK,
            false => outward,
        };
        let far = translate(
            center,
            scale(normalize(direction), self.width.max(self.height) * 2.0),
        );
        let crossings = self.intersect([point, far], 0.0);
        let distinct = crossings
            .iter()
            .enumerate()
            .filter(|&(index, &crossing)| {
                !crossings[..index]
                    .iter()
                    .any(|&earlier| points_equal(earlier, crossing))
            })
            .count();
        distinct % 2 == 1
    }

    /// `hitElementItself` testing the inside: whether the point is in the shape or within
    /// `threshold` of its outline.
    pub fn hit(&self, point: Point, threshold: f64) -> bool {
        let bounds = self.bounds_at(0.0);
        let adjusted = match self.angle == 0.0 {
            true => point,
            false => rotate(point, bounds_center(bounds), -self.angle),
        };
        let padded = [
            bounds[0] - threshold,
            bounds[1] - threshold,
            bounds[2] + threshold,
            bounds[3] + threshold,
        ];
        within_bounds(adjusted, padded)
            && (self.contains(point) || self.distance(point) <= threshold)
    }

    /// `isPointInBindingArea` at zoom 1: whether an arrow end there could bind to the shape.
    pub fn in_binding_area(&self, point: Point) -> bool {
        let reach = BINDING_DISTANCE.max(MIN_PROXIMITY);
        let near = [
            point[0] - reach,
            point[1] - reach,
            point[0] + reach,
            point[1] + reach,
        ];
        if !bounds_intersect(near, self.bounds()) {
            return false;
        }
        let inside = self.contains(point);
        if inside && self.frame {
            return false;
        }
        let distance = self.distance(point);
        inside || distance <= BINDING_DISTANCE && -distance > -BINDING_DISTANCE
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn rectangle(stroke_width: f64) -> Outline {
        Outline {
            form: Form::Rectanguloid,
            x: 0.0,
            y: 0.0,
            width: 160.0,
            height: 80.0,
            angle: 0.0,
            stroke_width,
            roundness: None,
            radius: 0.0,
            frame: false,
        }
    }

    #[test_case(2.0 => 6.0; "medium_stroke")]
    #[test_case(4.0 => 7.0; "bold_stroke")]
    fn gap_grows_with_the_stroke(stroke_width: f64) -> f64 {
        rectangle(stroke_width).gap()
    }

    #[test]
    fn a_segment_crosses_the_side_moved_out_by_the_gap() {
        let crossings = rectangle(2.0).intersect([[400.0, 40.0], [100.0, 40.0]], 6.0);
        assert_eq!(crossings, vec![[166.0, 40.0]]);
    }

    #[test_case([80.0, 40.0] => true; "center")]
    #[test_case([170.0, 40.0] => false; "right_of_it")]
    fn contains_only_inside(point: Point) -> bool {
        rectangle(2.0).contains(point)
    }

    #[test_case(Some(Roundness::Proportional), 100.0 => 25.0; "proportional")]
    #[test_case(Some(Roundness::Adaptive(None)), 100.0 => 25.0; "adaptive_below_cutoff")]
    #[test_case(Some(Roundness::Adaptive(None)), 400.0 => 32.0; "adaptive_above_cutoff")]
    #[test_case(None, 100.0 => 0.0; "sharp")]
    fn corner_radius_follows_the_roundness(roundness: Option<Roundness>, size: f64) -> f64 {
        corner_radius(size, roundness)
    }
}
