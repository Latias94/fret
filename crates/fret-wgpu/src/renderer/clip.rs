//! Clip scopes share the instance buffer with drawable quads.

use bytemuck::cast;
use fret_render::{ClipShape, Corners, Rect};

use super::{Bounds, Geometry, IDENTITY, Matrix, QuadInstance, affine_xy, transformed_bounds};

#[derive(Debug, Clone, Copy)]
pub(super) struct ClipState {
    pub(super) rect: Bounds,
    pub(super) chain: u32,
}

impl ClipState {
    const EMPTY: Self = Self::new(Bounds {
        min: [0.0; 2],
        max: [0.0; 2],
    });

    pub(super) const fn new(rect: Bounds) -> Self {
        Self { rect, chain: 0 }
    }
}

impl Geometry {
    pub(super) fn clip_shape(
        &mut self,
        parent: ClipState,
        shape: ClipShape,
        transform: usize,
    ) -> ClipState {
        let local = Bounds::from_rect(shape.bounds);
        if parent.rect.is_empty() || local.is_empty() || !finite_bounds(local) {
            return ClipState::EMPTY;
        }
        let matrix = self.transforms[transform];
        let radii = radii(shape.corners);
        if radii == [0.0; 4]
            && axis_aligned(matrix)
            && let Some(bounds) = transformed_bounds(local, matrix).filter(|&b| finite_bounds(b))
        {
            return ClipState {
                rect: parent.rect.intersection(bounds),
                ..parent
            };
        }

        let Some([x, y, w]) = clip_inverse_rows(matrix) else {
            return ClipState::EMPTY;
        };
        // The clip's coordinate system stays fixed across subsequent transform changes.
        let chain = self.register_auxiliary(QuadInstance {
            bounds: cast(shape.bounds),
            params: [x, y, w, radii, [0.0; 4]],
            meta: [parent.chain, 0, 0, 0],
            ..QuadInstance::default()
        });
        ClipState { chain, ..parent }
    }

    pub(super) fn texture_clip(
        &mut self,
        parent: ClipState,
        bounds: Rect,
        corners: Corners,
        transform: usize,
    ) -> ClipState {
        if corners == Corners::default() {
            return parent;
        }
        self.clip_shape(parent, ClipShape::new(bounds, corners), transform)
    }
}

fn finite_bounds(bounds: Bounds) -> bool {
    bounds.as_array().into_iter().all(f32::is_finite)
}

fn radii(corners: Corners) -> [f32; 4] {
    cast::<_, [f32; 4]>(corners).map(|radius| {
        if radius.is_finite() {
            radius.max(0.0)
        } else {
            0.0
        }
    })
}

fn axis_aligned(matrix: Matrix) -> bool {
    let [x, y, z, _] = matrix;
    affine_xy(matrix)
        && z[0] == 0.0
        && z[1] == 0.0
        && z[3] == 0.0
        && (x[1] == 0.0 && y[0] == 0.0 || x[0] == 0.0 && y[1] == 0.0)
}

fn clip_inverse_rows(mut matrix: Matrix) -> Option<[[f32; 4]; 3]> {
    if matrix == IDENTITY {
        return Some([IDENTITY[0], IDENTITY[1], IDENTITY[3]]);
    }
    if matrix[2][0] == 0.0 && matrix[2][1] == 0.0 && matrix[2][3] == 0.0 {
        // A planar transform can collapse z and still have invertible clip coordinates.
        matrix[2][2] = 1.0;
    }
    if !matrix.into_iter().flatten().all(f32::is_finite) {
        return None;
    }
    let mut rows: [[f64; 8]; 4] = std::array::from_fn(|row| {
        std::array::from_fn(|column| {
            if column < 4 {
                f64::from(matrix[column][row])
            } else {
                f64::from(u8::from(column - 4 == row))
            }
        })
    });
    for column in 0..4 {
        let pivot =
            (column..4).max_by(|&a, &b| rows[a][column].abs().total_cmp(&rows[b][column].abs()))?;
        rows.swap(column, pivot);
        let divisor = rows[column][column];
        if divisor == 0.0 {
            return None;
        }
        rows[column].iter_mut().for_each(|value| *value /= divisor);
        let basis = rows[column];
        for (row, entries) in rows.iter_mut().enumerate() {
            if row != column {
                let factor = entries[column];
                for (value, term) in entries.iter_mut().zip(basis) {
                    *value -= factor * term;
                }
            }
        }
    }
    let inverse = [0, 1, 3].map(|row| std::array::from_fn(|col| rows[row][4 + col] as f32));
    inverse
        .into_iter()
        .flatten()
        .all(f32::is_finite)
        .then_some(inverse)
}
