//! Planar projection and hit-test math for transforms of the local z=0 plane.

use crate::{Affine2d, Rect};

const NEAR_W: f64 = 1.0e-4_f32 as f64;

/// Column-major homography from local `[x, y, 1]` to homogeneous `[x', y', w']`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Homography2d(pub [[f32; 3]; 3]);

impl Homography2d {
    /// Identity projection of the local plane.
    pub const IDENTITY: Self = Self::from_affine(Affine2d::IDENTITY);

    /// Embeds an affine transform with a constant homogeneous `w` of one.
    #[must_use]
    pub const fn from_affine(affine: Affine2d) -> Self {
        let [xx, xy, yx, yy, tx, ty] = affine.to_cols_array();
        Self([[xx, xy, 0.0], [yx, yy, 0.0], [tx, ty, 1.0]])
    }

    /// Restricts a column-major 4×4 transform to local z=0 and projected x, y, and w.
    #[must_use]
    pub const fn from_mat4_z0([x, y, _, translation]: [[f32; 4]; 4]) -> Self {
        Self([
            [x[0], x[1], x[3]],
            [y[0], y[1], y[3]],
            [translation[0], translation[1], translation[3]],
        ])
    }

    /// Applies `rhs` first, then `self`, without an intermediate perspective divide.
    #[must_use]
    pub fn compose(self, rhs: Self) -> Self {
        let matrix = self.wide();
        Self(
            rhs.wide()
                .map(|column| apply(matrix, column).map(|v| v as f32)),
        )
    }

    /// Inverts a finite, nonsingular matrix when its inverse fits in `f32`.
    #[must_use]
    pub fn inverse(self) -> Option<Self> {
        let [x, y, translation] = self.wide();
        let cross = |[ax, ay, az]: [f64; 3], [bx, by, bz]: [f64; 3]| {
            [ay * bz - az * by, az * bx - ax * bz, ax * by - ay * bx]
        };
        let rows = [cross(y, translation), cross(translation, x), cross(x, y)];
        let det: f64 = x.into_iter().zip(rows[0]).map(|(a, b)| a * b).sum();
        if !det.is_finite() || det == 0.0 {
            return None;
        }
        let columns = std::array::from_fn(|column| rows.map(|row| (row[column] / det) as f32));
        columns
            .iter()
            .flatten()
            .all(|value| value.is_finite())
            .then_some(Self(columns))
    }

    /// Projects a point when its forward homogeneous `w` exceeds `1e-4`.
    #[must_use]
    pub fn point(self, [x, y]: [f32; 2]) -> Option<[f32; 2]> {
        let homogeneous = apply(self.wide(), [f64::from(x), f64::from(y), 1.0]);
        if homogeneous[2] <= NEAR_W {
            return None;
        }
        divide(homogeneous)
    }

    /// Maps a projected point back to the visible part of the local plane.
    #[must_use]
    pub fn unproject(self, point: [f32; 2]) -> Option<[f32; 2]> {
        self.unproject_with_inverse(self.inverse()?, point)
    }

    /// Like [`Self::unproject`], using a cached inverse of `self`.
    ///
    /// The inverse's homogeneous `w` can be arbitrarily small without indicating a near-plane
    /// crossing. The visibility check uses the original forward transform.
    #[must_use]
    pub fn unproject_with_inverse(self, inverse: Self, [x, y]: [f32; 2]) -> Option<[f32; 2]> {
        let local = divide(apply(inverse.wide(), [f64::from(x), f64::from(y), 1.0]))?;
        let [x, y] = local.map(f64::from);
        let [x_col, y_col, translation] = self.0;
        let w = f64::from(x_col[2]) * x + f64::from(y_col[2]) * y + f64::from(translation[2]);
        (w.is_finite() && w > NEAR_W).then_some(local)
    }

    /// Bounds the part of a rectangle in front of the near plane at `w = 1e-4`.
    ///
    /// Clips crossing edges in homogeneous coordinates before dividing. Returns `None` when
    /// nothing is visible or the bounds cannot be represented by a finite `Rect`.
    #[must_use]
    pub fn bounds(self, rect: Rect) -> Option<Rect> {
        let [left, top, width, height] = [rect.x, rect.y, rect.width, rect.height].map(f64::from);
        if width < 0.0 || height < 0.0 {
            return None;
        }
        let (right, bottom) = (left + width, top + height);
        let matrix = self.wide();
        let corners = [[left, top], [right, top], [right, bottom], [left, bottom]]
            .map(|[x, y]| apply(matrix, [x, y, 1.0]));
        if !corners.iter().flatten().all(|value| value.is_finite()) {
            return None;
        }

        let mut min = [f64::INFINITY; 2];
        let mut max = [f64::NEG_INFINITY; 2];
        let mut include = |[x, y, w]: [f64; 3]| {
            for (axis, value) in [x / w, y / w].into_iter().enumerate() {
                min[axis] = min[axis].min(value);
                max[axis] = max[axis].max(value);
            }
        };
        for (index, corner) in corners.into_iter().enumerate() {
            let next = corners[(index + 1) % corners.len()];
            let front = corner[2] > NEAR_W;
            if front {
                include(corner);
            }
            if front != (next[2] > NEAR_W) {
                let (inside, outside) = if front {
                    (corner, next)
                } else {
                    (next, corner)
                };
                let span = inside[2] - outside[2];
                let inside_weight = (NEAR_W - outside[2]) / span;
                let outside_weight = (inside[2] - NEAR_W) / span;
                include([
                    inside[0] * inside_weight + outside[0] * outside_weight,
                    inside[1] * inside_weight + outside[1] * outside_weight,
                    NEAR_W,
                ]);
            }
        }
        Rect::enclosing(min, max)
    }

    fn wide(self) -> [[f64; 3]; 3] {
        self.0.map(|column| column.map(f64::from))
    }
}

fn apply(matrix: [[f64; 3]; 3], [x, y, w]: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|row| matrix[0][row] * x + matrix[1][row] * y + matrix[2][row] * w)
}

fn divide([x, y, w]: [f64; 3]) -> Option<[f32; 2]> {
    if !w.is_finite() || w == 0.0 {
        return None;
    }
    let point = [(x / w) as f32, (y / w) as f32];
    point.into_iter().all(f32::is_finite).then_some(point)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_z0_columns_and_composes_without_dividing_in_between() {
        let transform = Homography2d::from_mat4_z0([
            [2.0, 3.0, 7.0, 0.25],
            [-1.0, 4.0, 12.0, 0.125],
            [90.0, 91.0, 92.0, 93.0],
            [5.0, -2.0, 19.0, 1.0],
        ]);
        assert_eq!(
            transform.0,
            [[2.0, 3.0, 0.25], [-1.0, 4.0, 0.125], [5.0, -2.0, 1.0]]
        );
        assert_eq!(transform.point([2.0, 4.0]), Some([2.5, 10.0]));
        let translation = Homography2d::from_affine(Affine2d::translation([2.0, 4.0]));
        assert_eq!(
            transform.compose(translation).point([0.0; 2]),
            Some([2.5, 10.0])
        );
        assert_eq!(
            translation.compose(transform).point([2.0, 4.0]),
            Some([4.5, 14.0])
        );
        assert_eq!(transform.compose(Homography2d::IDENTITY), transform);

        let affine = Affine2d::from_cols([2.0, 1.0], [-1.0, 2.0], [3.0, 2.0]);
        let homography = Homography2d::from_affine(affine);
        let rect = Rect::new(0.0, 1.0, 4.0, 2.0);
        assert_eq!(homography, Homography2d::from_mat4_z0(affine.matrix()));
        assert_eq!(homography.bounds(rect), Some(affine.bounds(rect)));
    }

    #[test]
    fn inverts_a_projective_matrix_with_translation_and_skew() {
        let forward = Homography2d([[1.25, -0.5, 0.0625], [0.25, 2.0, -0.125], [9.0, -5.0, 1.0]]);
        let inverse = forward.inverse().unwrap();
        for point in [[0.0; 2], [1.0, 4.0], [-3.0, -1.0], [80.0, -20.0]] {
            let projected = forward.point(point).unwrap();
            let recovered = forward.unproject_with_inverse(inverse, projected).unwrap();
            assert_eq!(Some(recovered), forward.unproject(projected));
            assert!((recovered[0] - point[0]).abs() < 2e-5, "{recovered:?}");
            assert!((recovered[1] - point[1]).abs() < 2e-5, "{recovered:?}");
        }
    }

    #[test]
    fn unproject_checks_forward_visibility_not_the_inverse_epsilon() {
        let scale = 1.0e8;
        let front = Homography2d([[scale, 0.0, 0.0], [0.0, scale, 0.0], [0.0, 0.0, scale]]);
        let point = [2.0, -3.0];
        let inverse = front.inverse().unwrap();
        assert_eq!(inverse.point(point), None);
        assert_eq!(front.unproject_with_inverse(inverse, point), Some(point));

        let behind = Homography2d(front.0.map(|column| column.map(|value| -value)));
        assert_eq!(behind.point(point), None);
        assert_eq!(behind.unproject(point), None);

        let perspective = Homography2d([[1.0, 0.0, 1.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        assert_eq!(perspective.unproject([0.5, 0.0]), Some([1.0, 0.0]));
        assert_eq!(perspective.unproject([1.0, 0.0]), None);
        assert_eq!(perspective.unproject([2.0, 0.0]), None);
    }

    #[test]
    fn rejects_degenerate_and_non_finite_inputs_and_uses_a_strict_near_plane() {
        let bounds = Rect::new(0.0, 0.0, 1.0, 1.0);
        let transform = |w| Homography2d([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, w]]);
        let near = NEAR_W as f32;
        let at_plane = transform(near);
        assert_eq!(at_plane.point([0.0; 2]), None);
        assert_eq!(at_plane.unproject([0.0; 2]), None);
        assert_eq!(at_plane.bounds(bounds), None);
        assert_eq!(transform(near.next_up()).point([0.0; 2]), Some([0.0; 2]));

        let singular = transform(0.0);
        assert_eq!(singular.inverse(), None);
        assert_eq!(singular.unproject([0.0; 2]), None);
        let dependent_cols = Homography2d([[1.0, 2.0, 3.0], [0.0, 1.0, 1.0], [1.0, 3.0, 4.0]]);
        assert_eq!(dependent_cols.inverse(), None);
        for value in [f32::NAN, f32::INFINITY] {
            let invalid = transform(value);
            assert_eq!(invalid.inverse(), None);
            assert_eq!(invalid.point([0.0; 2]), None);
            assert_eq!(invalid.bounds(bounds), None);
            assert_eq!(Homography2d::IDENTITY.point([value, 0.0]), None);
        }
        assert_eq!(
            Homography2d::IDENTITY.bounds(Rect::new(0.0, 0.0, -1.0, 1.0)),
            None
        );
    }

    #[test]
    fn projective_bounds_include_clipped_edges_and_exclude_fully_behind_regions() {
        let transform = Homography2d([[1.0, 0.0, 1.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        assert_eq!(transform.bounds(Rect::new(-4.0, 0.0, 1.0, 1.0)), None);
        assert_eq!(
            transform.bounds(Rect::new(0.0, 0.0, 1.0, 2.0)),
            Some(Rect::new(0.0, 0.0, 0.5, 2.0))
        );
        let clipped = transform.bounds(Rect::new(-2.0, -1.0, 3.0, 3.0)).unwrap();
        let edge = (1.0 / NEAR_W) as f32;
        assert!((clipped.x - (1.0 - edge)).abs() < 0.01);
        assert!((clipped.y + edge).abs() < 0.01);
        assert!((clipped.x + clipped.width - 0.5).abs() < 0.01);
        assert!((clipped.y + clipped.height - 2.0 * edge).abs() < 0.01);
        for x in [-0.999_89, -0.99, -0.5, 0.0, 1.0] {
            for y in [-1.0, 0.0, 2.0] {
                let [x, y] = transform.point([x, y]).unwrap();
                assert!(clipped.contains(x, y));
            }
        }
    }
}
