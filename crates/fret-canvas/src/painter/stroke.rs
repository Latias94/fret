use super::{
    Point, Stroke,
    geometry::{Segment, turn},
};

#[derive(Debug, Default)]
pub(super) struct StrokeUnion {
    segments: Vec<Option<Segment>>,
    edges: Vec<Edge>,
    events: Vec<f64>,
    active: Vec<Edge>,
    triangles: Vec<[Point; 3]>,
}

impl StrokeUnion {
    pub(super) fn joined_triangles(
        &mut self,
        points: &[Point],
        stroke: Stroke,
        closed: bool,
    ) -> &[[Point; 3]] {
        let Self {
            segments,
            edges,
            events,
            active,
            triangles,
        } = self;
        segments.clear();
        edges.clear();
        segments.extend(
            points
                .windows(2)
                .map(|pair| Segment::new(pair[0], pair[1], stroke)),
        );
        if closed {
            segments.push(Segment::new(points[points.len() - 1], points[0], stroke));
        }

        for segment in segments.iter().flatten() {
            add_contour(edges, segment.corners);
        }
        for index in 0..segments.len() {
            let next = (index + 1) % segments.len();
            if next == 0 && !closed {
                break;
            }
            let (Some(incoming), Some(outgoing)) = (segments[index], segments[next]) else {
                continue;
            };
            let joint = points[next];
            let previous = points[index];
            let following = points[(next + 1) % points.len()];
            let direction = turn(previous, joint, following);
            if direction > 0.0 {
                add_contour(edges, [joint, incoming.corners[1], outgoing.corners[0]]);
            } else if direction < 0.0 {
                add_contour(edges, [joint, outgoing.corners[3], incoming.corners[2]]);
            }
        }
        tessellate_union(edges, events, active, triangles);
        triangles
    }
}

#[derive(Debug, Clone, Copy)]
struct Edge {
    left: [f64; 2],
    right: [f64; 2],
    winding: i32,
}

impl Edge {
    fn height(self, coord: f64) -> f64 {
        let fraction = (coord - self.left[0]) / (self.right[0] - self.left[0]);
        (1.0 - fraction) * self.left[1] + fraction * self.right[1]
    }

    fn crossing(self, other: Self) -> Option<f64> {
        let left = self.left[0].max(other.left[0]);
        let right = self.right[0].min(other.right[0]);
        if left >= right {
            return None;
        }
        let from = self.height(left) - other.height(left);
        let to = self.height(right) - other.height(right);
        if from == 0.0 || to == 0.0 || from.is_sign_positive() == to.is_sign_positive() {
            return None;
        }
        let crossing = (right - left).mul_add(from / (from - to), left);
        (left < crossing && crossing < right).then_some(crossing)
    }
}

fn add_contour<const SIZE: usize>(edges: &mut Vec<Edge>, points: [Point; SIZE]) {
    for (from, to) in points.into_iter().zip(points.into_iter().cycle().skip(1)) {
        if from[0] < to[0] {
            edges.push(Edge {
                left: from.map(f64::from),
                right: to.map(f64::from),
                winding: 1,
            });
        } else if to[0] < from[0] {
            edges.push(Edge {
                left: to.map(f64::from),
                right: from.map(f64::from),
                winding: -1,
            });
        }
    }
}

/// Partitions the nonzero-winding union into disjoint trapezoids. Edge order is fixed
/// inside each slab bounded by vertices or intersections.
fn tessellate_union(
    edges: &mut [Edge],
    events: &mut Vec<f64>,
    active: &mut Vec<Edge>,
    triangles: &mut Vec<[Point; 3]>,
) {
    edges.sort_unstable_by(|first, second| first.left[0].total_cmp(&second.left[0]));
    events.clear();
    active.clear();
    triangles.clear();
    for (index, &edge) in edges.iter().enumerate() {
        events.extend([edge.left[0], edge.right[0]]);
        events.extend(
            edges[index + 1..]
                .iter()
                .take_while(|other| other.left[0] < edge.right[0])
                .filter_map(|&other| edge.crossing(other)),
        );
    }
    events.sort_unstable_by(f64::total_cmp);
    events.dedup();

    let mut remaining = edges.iter().copied().peekable();
    for pair in events.windows(2) {
        let (left, right) = (pair[0], pair[1]);
        active.retain(|edge| edge.right[0] > left);
        while let Some(edge) = remaining.next_if(|edge| edge.left[0] <= left) {
            active.push(edge);
        }
        let middle = left.midpoint(right);
        active.sort_unstable_by(|first, second| {
            first
                .height(middle)
                .total_cmp(&second.height(middle))
                .then_with(|| second.winding.cmp(&first.winding))
        });
        let mut winding = 0;
        let mut top = None;
        for &edge in active.iter() {
            let previous = winding;
            winding += edge.winding;
            if previous == 0 && winding != 0 {
                top = Some(edge);
            } else if winding == 0
                && let Some(top) = top.take()
            {
                append_trapezoid(triangles, left, right, top, edge);
            }
        }
    }
}

fn append_trapezoid(
    triangles: &mut Vec<[Point; 3]>,
    left: f64,
    right: f64,
    top: Edge,
    bottom: Edge,
) {
    let corner = |coord, edge: Edge| [coord as f32, edge.height(coord) as f32];
    let [first, second, third, fourth] = [
        corner(left, top),
        corner(right, top),
        corner(right, bottom),
        corner(left, bottom),
    ];
    for triangle in [[first, second, third], [first, third, fourth]] {
        if turn(triangle[0], triangle[1], triangle[2]) > 0.0 {
            triangles.push(triangle);
        }
    }
}
