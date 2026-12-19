//! Spatial queries over picture scene objects.
//!
//! Lines, polylines and closed polygons use their vertices for exact geometry; every other kind
//! is approximated by its bounding box. Structural nodes are never returned.

use super::SceneObject;

const KIND_LINE: u32 = 1;
const KIND_POLYLINE: u32 = 5;
const KIND_POLYGON: u32 = 19;
const KIND_TRIANGLE: u32 = 20;
const KIND_STRUCTURE: u32 = 101;
const KIND_CANVAS: u32 = 1001;

/// Numerical slack used for closed boundaries and collinearity.
const EPS: f64 = 1e-9;
const AREA_EPS: f64 = 1e-12;

/// Selection mode for [`select`].
#[derive(Debug, Copy, Clone)]
pub enum Mode {
    /// The whole object is inside the selection rectangle.
    Contained,
    /// Any part of the object touches or overlaps the selection rectangle.
    Intersects,
    /// The object's bounding-box centre is inside the selection rectangle.
    Center,
}

#[derive(Clone, Copy)]
struct Bounds {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

/// Select objects by rectangle in drawing order, returning indices into `objects`.
pub fn select(objects: &[SceneObject], rect: [f64; 4], mode: Mode) -> Vec<usize> {
    let Some(rect) = valid_rect(rect) else {
        return Vec::new();
    };
    objects
        .iter()
        .enumerate()
        .filter_map(|(index, object)| object_selects(object, rect, mode).then_some(index))
        .collect()
}

/// Hit-test objects at `at`, returning indices into `objects` with the topmost drawn first.
pub fn hit(objects: &[SceneObject], at: [f64; 2], tolerance: f64) -> Vec<usize> {
    if !point_is_valid(at) || !tolerance.is_finite() || tolerance < 0.0 {
        return Vec::new();
    }
    objects
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(index, object)| object_hits(object, at, tolerance).then_some(index))
        .collect()
}

fn object_selects(object: &SceneObject, rect: Bounds, mode: Mode) -> bool {
    if is_structural(object.kind) {
        return false;
    }
    let Some(bounds) = object_bounds(object) else {
        return false;
    };

    if matches!(mode, Mode::Center) {
        return bounds_center_in_rect(bounds, rect);
    }

    match object.kind {
        KIND_LINE | KIND_POLYLINE => line_selects(object, rect, mode),
        KIND_POLYGON | KIND_TRIANGLE => polygon_selects(object, rect, mode),
        _ => bounds_selects(bounds, rect, mode),
    }
}

fn object_hits(object: &SceneObject, at: [f64; 2], tolerance: f64) -> bool {
    if is_structural(object.kind) {
        return false;
    }
    let Some(bounds) = object_bounds(object) else {
        return false;
    };

    match object.kind {
        KIND_LINE | KIND_POLYLINE => line_hits(object, at, tolerance),
        KIND_POLYGON | KIND_TRIANGLE => polygon_hits(object, at, tolerance),
        _ => {
            let pad = tolerance + EPS;
            at[0] >= bounds.x0 - pad
                && at[0] <= bounds.x1 + pad
                && at[1] >= bounds.y0 - pad
                && at[1] <= bounds.y1 + pad
        }
    }
}

fn is_structural(kind: u32) -> bool {
    matches!(kind, KIND_STRUCTURE | KIND_CANVAS)
}

fn object_bounds(object: &SceneObject) -> Option<Bounds> {
    let [x, y, width, height] = object.bounds?;
    if !x.is_finite()
        || !y.is_finite()
        || !width.is_finite()
        || !height.is_finite()
        || width < 0.0
        || height < 0.0
    {
        return None;
    }
    let x1 = x + width;
    let y1 = y + height;
    if !x1.is_finite() || !y1.is_finite() {
        return None;
    }
    Some(Bounds {
        x0: x,
        y0: y,
        x1,
        y1,
    })
}

fn valid_rect(rect: [f64; 4]) -> Option<Bounds> {
    let [x, y, width, height] = rect;
    if !x.is_finite()
        || !y.is_finite()
        || !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
    {
        return None;
    }
    let x1 = x + width;
    let y1 = y + height;
    if !x1.is_finite() || !y1.is_finite() {
        return None;
    }
    Some(Bounds {
        x0: x,
        y0: y,
        x1,
        y1,
    })
}

fn point_is_valid(point: [f64; 2]) -> bool {
    point[0].is_finite() && point[1].is_finite()
}

fn valid_vertices(object: &SceneObject, minimum: usize) -> Option<&[[f64; 2]]> {
    let vertices = object.vertices.as_slice();
    (vertices.len() >= minimum && vertices.iter().copied().all(point_is_valid)).then_some(vertices)
}

fn point_in_rect(point: [f64; 2], rect: Bounds) -> bool {
    point[0] >= rect.x0 - EPS
        && point[0] <= rect.x1 + EPS
        && point[1] >= rect.y0 - EPS
        && point[1] <= rect.y1 + EPS
}

fn bounds_center(bounds: Bounds) -> [f64; 2] {
    [
        bounds.x0 + (bounds.x1 - bounds.x0) * 0.5,
        bounds.y0 + (bounds.y1 - bounds.y0) * 0.5,
    ]
}

fn bounds_center_in_rect(bounds: Bounds, rect: Bounds) -> bool {
    point_in_rect(bounds_center(bounds), rect)
}

fn bounds_selects(bounds: Bounds, rect: Bounds, mode: Mode) -> bool {
    match mode {
        Mode::Contained => {
            bounds.x0 >= rect.x0 - EPS
                && bounds.y0 >= rect.y0 - EPS
                && bounds.x1 <= rect.x1 + EPS
                && bounds.y1 <= rect.y1 + EPS
        }
        Mode::Intersects => {
            bounds.x0 <= rect.x1 + EPS
                && bounds.x1 >= rect.x0 - EPS
                && bounds.y0 <= rect.y1 + EPS
                && bounds.y1 >= rect.y0 - EPS
        }
        Mode::Center => bounds_center_in_rect(bounds, rect),
    }
}

fn line_selects(object: &SceneObject, rect: Bounds, mode: Mode) -> bool {
    let Some(vertices) = valid_vertices(object, 2) else {
        return false;
    };
    match mode {
        Mode::Contained => vertices.iter().all(|point| point_in_rect(*point, rect)),
        Mode::Intersects => vertices
            .windows(2)
            .any(|pair| segment_hits_rect(pair[0], pair[1], rect)),
        Mode::Center => false,
    }
}

fn polygon_selects(object: &SceneObject, rect: Bounds, mode: Mode) -> bool {
    let Some(vertices) = valid_vertices(object, 3) else {
        return false;
    };
    match mode {
        Mode::Contained => vertices.iter().all(|point| point_in_rect(*point, rect)),
        Mode::Intersects => polygon_hits_rect(vertices, rect),
        Mode::Center => false,
    }
}

fn line_hits(object: &SceneObject, at: [f64; 2], tolerance: f64) -> bool {
    let Some(vertices) = valid_vertices(object, 2) else {
        return false;
    };
    let limit = tolerance + EPS;
    vertices
        .windows(2)
        .any(|pair| distance_point_segment(at, pair[0], pair[1]) <= limit)
}

fn polygon_hits(object: &SceneObject, at: [f64; 2], tolerance: f64) -> bool {
    let Some(vertices) = valid_vertices(object, 3) else {
        return false;
    };
    if point_in_polygon(at, vertices) {
        return true;
    }
    let limit = tolerance + EPS;
    let count = vertices.len();
    (0..count).any(|index| {
        distance_point_segment(at, vertices[index], vertices[(index + 1) % count]) <= limit
    })
}

fn polygon_hits_rect(vertices: &[[f64; 2]], rect: Bounds) -> bool {
    if vertices.iter().any(|point| point_in_rect(*point, rect)) {
        return true;
    }
    let count = vertices.len();
    for index in 0..count {
        let a = vertices[index];
        let b = vertices[(index + 1) % count];
        if segment_hits_rect(a, b, rect) {
            return true;
        }
    }
    let corners = rect_corners(rect);
    corners
        .iter()
        .any(|corner| point_in_polygon(*corner, vertices))
}

fn rect_corners(rect: Bounds) -> [[f64; 2]; 4] {
    [
        [rect.x0, rect.y0],
        [rect.x1, rect.y0],
        [rect.x1, rect.y1],
        [rect.x0, rect.y1],
    ]
}

fn segment_hits_rect(a: [f64; 2], b: [f64; 2], rect: Bounds) -> bool {
    if point_in_rect(a, rect) || point_in_rect(b, rect) {
        return true;
    }
    let corners = rect_corners(rect);
    (0..4).any(|index| segments_intersect(a, b, corners[index], corners[(index + 1) % 4]))
}

fn point_in_polygon(point: [f64; 2], vertices: &[[f64; 2]]) -> bool {
    let count = vertices.len();
    if count < 3 {
        return false;
    }

    let mut twice_area = 0.0;
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for index in 0..count {
        let a = vertices[index];
        let b = vertices[(index + 1) % count];
        if point_on_segment(point, a, b) {
            return true;
        }
        twice_area += a[0] * b[1] - b[0] * a[1];
        min_x = min_x.min(a[0]);
        min_y = min_y.min(a[1]);
        max_x = max_x.max(a[0]);
        max_y = max_y.max(a[1]);
    }

    let span = (max_x - min_x).hypot(max_y - min_y);
    if twice_area.abs() <= AREA_EPS * span * span.max(1.0) {
        return false;
    }

    let mut inside = false;
    for index in 0..count {
        let a = vertices[index];
        let b = vertices[(index + 1) % count];
        if (a[1] > point[1]) != (b[1] > point[1]) {
            let crossing_x = a[0] + (point[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if point[0] < crossing_x {
                inside = !inside;
            }
        }
    }
    inside
}

fn distance_point_segment(point: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let length_sq = dx * dx + dy * dy;
    if length_sq == 0.0 {
        return (point[0] - a[0]).hypot(point[1] - a[1]);
    }
    let t = (((point[0] - a[0]) * dx + (point[1] - a[1]) * dy) / length_sq).clamp(0.0, 1.0);
    let nearest_x = a[0] + t * dx;
    let nearest_y = a[1] + t * dy;
    (point[0] - nearest_x).hypot(point[1] - nearest_y)
}

fn point_on_segment(point: [f64; 2], a: [f64; 2], b: [f64; 2]) -> bool {
    distance_point_segment(point, a, b) <= EPS
}

fn orientation(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn orientation_epsilon(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    let ab_x = (b[0] - a[0]).abs();
    let ab_y = (b[1] - a[1]).abs();
    let ac_x = (c[0] - a[0]).abs();
    let ac_y = (c[1] - a[1]).abs();
    1e-12 * (ab_x * ac_y).max(ab_y * ac_x).max(1.0)
}

fn segments_intersect(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    if a[0].max(b[0]) < c[0].min(d[0]) - EPS
        || c[0].max(d[0]) < a[0].min(b[0]) - EPS
        || a[1].max(b[1]) < c[1].min(d[1]) - EPS
        || c[1].max(d[1]) < a[1].min(b[1]) - EPS
    {
        return false;
    }

    let o1 = orientation(a, b, c);
    let o2 = orientation(a, b, d);
    let o3 = orientation(c, d, a);
    let o4 = orientation(c, d, b);
    let e1 = orientation_epsilon(a, b, c);
    let e2 = orientation_epsilon(a, b, d);
    let e3 = orientation_epsilon(c, d, a);
    let e4 = orientation_epsilon(c, d, b);

    if ((o1 > e1 && o2 < -e2) || (o1 < -e1 && o2 > e2))
        && ((o3 > e3 && o4 < -e4) || (o3 < -e3 && o4 > e4))
    {
        return true;
    }
    (o1.abs() <= e1 && point_on_segment(c, a, b))
        || (o2.abs() <= e2 && point_on_segment(d, a, b))
        || (o3.abs() <= e3 && point_on_segment(a, c, d))
        || (o4.abs() <= e4 && point_on_segment(b, c, d))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(kind: u32, bounds: Option<[f64; 4]>, vertices: Vec<[f64; 2]>) -> SceneObject {
        SceneObject {
            path: "synthetic".to_owned(),
            id: None,
            kind,
            bounds,
            vertices,
            ..Default::default()
        }
    }

    fn bounds_of(vertices: &[[f64; 2]]) -> Option<[f64; 4]> {
        if vertices.is_empty() {
            return None;
        }
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for point in vertices {
            min_x = min_x.min(point[0]);
            min_y = min_y.min(point[1]);
            max_x = max_x.max(point[0]);
            max_y = max_y.max(point[1]);
        }
        Some([min_x, min_y, max_x - min_x, max_y - min_y])
    }

    fn shape(kind: u32, vertices: &[[f64; 2]]) -> SceneObject {
        object(kind, bounds_of(vertices), vertices.to_vec())
    }

    fn boxed(kind: u32, bounds: [f64; 4]) -> SceneObject {
        object(kind, Some(bounds), Vec::new())
    }

    #[test]
    fn select_preserves_order_and_skips_structures_but_keeps_groups() {
        let objects = vec![
            boxed(1001, [0.0, 0.0, 100.0, 100.0]),
            boxed(101, [0.0, 0.0, 100.0, 100.0]),
            boxed(1000, [1.0, 1.0, 10.0, 10.0]),
            shape(KIND_LINE, &[[2.0, 2.0], [8.0, 8.0]]),
            boxed(2, [2.0, 2.0, 4.0, 4.0]),
        ];
        assert_eq!(
            select(&objects, [0.0, 0.0, 20.0, 20.0], Mode::Contained),
            vec![2, 3, 4]
        );
    }

    #[test]
    fn contained_intersects_and_center_use_closed_rectangles() {
        let objects = vec![
            boxed(2, [0.0, 0.0, 10.0, 10.0]),
            boxed(2, [10.0, 2.0, 5.0, 2.0]),
            boxed(2, [10.01, 2.0, 5.0, 2.0]),
            boxed(2, [-2.0, 4.0, 4.0, 2.0]),
            boxed(2, [8.0, 8.0, 4.0, 4.0]),
        ];
        assert_eq!(
            select(&objects, [0.0, 0.0, 10.0, 10.0], Mode::Contained),
            vec![0]
        );
        assert_eq!(
            select(&objects, [0.0, 0.0, 10.0, 10.0], Mode::Intersects),
            vec![0, 1, 3, 4]
        );
        assert_eq!(
            select(&objects, [0.0, 0.0, 10.0, 10.0], Mode::Center),
            vec![0, 3, 4]
        );
    }

    #[test]
    fn diagonal_line_uses_segment_geometry_not_only_its_bounds() {
        let line = shape(KIND_LINE, &[[0.0, 0.0], [10.0, 10.0]]);
        let objects = vec![line];
        assert_eq!(
            select(&objects, [7.0, 1.0, 2.0, 2.0], Mode::Intersects),
            Vec::<usize>::new()
        );
        assert_eq!(
            select(&objects, [4.0, 4.0, 2.0, 2.0], Mode::Intersects),
            vec![0]
        );
        assert_eq!(
            select(&objects, [-1.0, -1.0, 12.0, 12.0], Mode::Contained),
            vec![0]
        );
        assert_eq!(hit(&objects, [5.0, 5.0], 0.0), vec![0]);
        assert!(hit(&objects, [5.0, 6.0], 0.0).is_empty());
        assert_eq!(hit(&objects, [5.5, 5.0], 0.5), vec![0]);
    }

    #[test]
    fn polyline_uses_every_segment_and_handles_zero_length_segments() {
        let polyline = shape(KIND_POLYLINE, &[[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]]);
        let objects = vec![polyline];
        assert_eq!(
            select(&objects, [2.0, 2.0, 2.0, 2.0], Mode::Intersects),
            Vec::<usize>::new()
        );
        assert!(hit(&objects, [5.0, 2.0], 0.9).is_empty());
        assert_eq!(hit(&objects, [5.0, 1.0], 1.0), vec![0]);
        assert_eq!(hit(&objects, [10.0, 10.0], 0.0), vec![0]);

        let point = shape(KIND_LINE, &[[5.0, 5.0], [5.0, 5.0]]);
        let point_objects = vec![point];
        assert_eq!(hit(&point_objects, [5.5, 5.0], 0.5), vec![0]);
        assert_eq!(
            select(&point_objects, [5.0, 5.0, 1.0, 1.0], Mode::Intersects),
            vec![0]
        );
        assert_eq!(
            select(&point_objects, [4.0, 4.0, 2.0, 2.0], Mode::Contained),
            vec![0]
        );
    }

    #[test]
    fn closed_polygon_contains_points_and_detects_rectangle_overlap() {
        let polygon = shape(
            KIND_POLYGON,
            &[[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]],
        );
        let objects = vec![polygon];

        assert_eq!(
            select(&objects, [2.0, 2.0, 4.0, 4.0], Mode::Intersects),
            vec![0]
        );
        assert_eq!(
            select(&objects, [2.0, 2.0, 4.0, 4.0], Mode::Contained),
            Vec::<usize>::new()
        );
        assert_eq!(
            select(&objects, [-1.0, -1.0, 12.0, 12.0], Mode::Contained),
            vec![0]
        );
        assert_eq!(
            select(&objects, [8.0, 8.0, 5.0, 5.0], Mode::Intersects),
            vec![0]
        );
        assert_eq!(
            select(&objects, [20.0, 20.0, 2.0, 2.0], Mode::Intersects),
            Vec::<usize>::new()
        );
        assert_eq!(
            select(&objects, [0.0, 0.0, 10.0, 10.0], Mode::Contained),
            vec![0]
        );

        assert_eq!(hit(&objects, [5.0, 5.0], 0.0), vec![0]);
        assert_eq!(hit(&objects, [0.0, 5.0], 0.0), vec![0]);
        assert!(hit(&objects, [11.0, 5.0], 0.9).is_empty());
        assert_eq!(hit(&objects, [11.0, 5.0], 1.0), vec![0]);
    }

    #[test]
    fn triangle_and_concave_polygon_respect_their_interiors() {
        let triangle = shape(KIND_TRIANGLE, &[[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]]);
        let objects = vec![triangle];
        assert_eq!(
            select(&objects, [7.0, 7.0, 2.0, 2.0], Mode::Intersects),
            Vec::<usize>::new()
        );
        assert_eq!(
            select(&objects, [4.0, 4.0, 2.0, 2.0], Mode::Intersects),
            vec![0]
        );
        assert_eq!(hit(&objects, [2.0, 2.0], 0.0), vec![0]);
        assert!(hit(&objects, [8.0, 8.0], 0.0).is_empty());

        let concave = shape(
            KIND_POLYGON,
            &[
                [0.0, 0.0],
                [10.0, 0.0],
                [10.0, 4.0],
                [4.0, 4.0],
                [4.0, 10.0],
                [0.0, 10.0],
            ],
        );
        let concave_objects = vec![concave];
        assert_eq!(
            select(&concave_objects, [5.0, 5.0, 3.0, 3.0], Mode::Intersects),
            Vec::<usize>::new()
        );
        assert!(hit(&concave_objects, [6.0, 6.0], 0.0).is_empty());
        assert_eq!(hit(&concave_objects, [2.0, 6.0], 0.0), vec![0]);
    }

    #[test]
    fn center_mode_uses_bounds_center_and_other_kinds_use_bounds() {
        let line = shape(KIND_LINE, &[[0.0, 0.0], [10.0, 10.0]]);
        let objects = vec![line];
        assert_eq!(
            select(&objects, [4.0, 4.0, 2.0, 2.0], Mode::Center),
            vec![0]
        );
        assert_eq!(
            select(&objects, [0.0, 0.0, 4.0, 4.0], Mode::Center),
            Vec::<usize>::new()
        );

        let group = boxed(1000, [10.0, 10.0, 20.0, 10.0]);
        let child = boxed(2, [12.0, 12.0, 2.0, 2.0]);
        let group_objects = vec![group, child];
        assert_eq!(
            select(&group_objects, [0.0, 0.0, 100.0, 100.0], Mode::Contained),
            vec![0, 1]
        );
        assert_eq!(hit(&group_objects, [13.0, 13.0], 0.0), vec![1, 0]);
    }

    #[test]
    fn hit_returns_topmost_first_and_skips_structures() {
        let objects = vec![
            boxed(2, [0.0, 0.0, 10.0, 10.0]),
            boxed(2, [2.0, 2.0, 10.0, 10.0]),
            boxed(1001, [0.0, 0.0, 100.0, 100.0]),
            boxed(101, [0.0, 0.0, 100.0, 100.0]),
            boxed(2, [4.0, 4.0, 10.0, 10.0]),
        ];
        assert_eq!(hit(&objects, [5.0, 5.0], 0.0), vec![4, 1, 0]);
    }

    #[test]
    fn missing_or_invalid_coordinates_never_hit() {
        let objects = vec![
            object(2, None, Vec::new()),
            object(2, Some([f64::NAN, 0.0, 5.0, 5.0]), Vec::new()),
            object(2, Some([0.0, 0.0, f64::INFINITY, 5.0]), Vec::new()),
            object(2, Some([0.0, 0.0, -5.0, 5.0]), Vec::new()),
            shape(KIND_LINE, &[[0.0, 0.0], [f64::NAN, 5.0]]),
            shape(KIND_POLYLINE, &[[0.0, 0.0]]),
            shape(KIND_POLYGON, &[[0.0, 0.0], [5.0, 0.0]]),
            object(KIND_LINE, Some([0.0, 0.0, 5.0, 5.0]), Vec::new()),
        ];
        assert_eq!(
            select(&objects, [-10.0, -10.0, 100.0, 100.0], Mode::Intersects),
            Vec::<usize>::new()
        );
        assert!(hit(&objects, [0.0, 0.0], 100.0).is_empty());
        assert_eq!(
            select(&objects, [f64::NAN, 0.0, 10.0, 10.0], Mode::Intersects),
            Vec::<usize>::new()
        );
        assert!(hit(&objects, [f64::NAN, 0.0], 0.0).is_empty());
        assert!(hit(&objects, [0.0, 0.0], -1.0).is_empty());
        assert!(hit(&objects, [0.0, 0.0], f64::INFINITY).is_empty());
    }

    #[test]
    fn degenerate_collinear_polygon_is_treated_as_its_edges() {
        let polygon = shape(KIND_POLYGON, &[[0.0, 0.0], [5.0, 0.0], [10.0, 0.0]]);
        let objects = vec![polygon];
        assert_eq!(
            select(&objects, [4.0, -1.0, 2.0, 2.0], Mode::Intersects),
            vec![0]
        );
        assert_eq!(
            select(&objects, [-1.0, -1.0, 12.0, 2.0], Mode::Contained),
            vec![0]
        );
        assert_eq!(hit(&objects, [5.0, 0.0], 0.0), vec![0]);
        assert!(hit(&objects, [5.0, 1.0], 0.0).is_empty());
        assert_eq!(hit(&objects, [5.0, 1.0], 1.0), vec![0]);
    }
}
