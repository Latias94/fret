//! Retain clip chains in their own storage buffer, materializing only referenced clips.

use bytemuck::{Pod, Zeroable, cast};
use fret_render::{ClipShape, Corners, Rect};

use super::{Bounds, Geometry, IDENTITY, Matrix, affine_xy, transformed_bounds};

#[derive(Debug, Clone, Copy)]
pub(super) struct ClipState {
    pub(super) rect: Bounds,
    pub(super) chain: u32,
    pub(super) shaped_chain: u32,
}

impl ClipState {
    const EMPTY: Self = Self::new(Bounds {
        min: [0.0; 2],
        max: [0.0; 2],
    });

    pub(super) const fn new(rect: Bounds) -> Self {
        Self {
            rect,
            chain: 0,
            shaped_chain: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, Pod, Zeroable)]
pub(crate) struct GpuClip {
    rect: [f32; 4],
    bounds: Rect,
    inverse: [[f32; 4]; 3],
    radii: [f32; 4],
    // Parent index and whether the clip requires a local contour test.
    meta: [u32; 4],
}

#[derive(Debug)]
pub(super) struct ClipRecord {
    gpu: GpuClip,
    packed: u32,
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
        let [_, _, z, _] = matrix;
        // The inverse clip applies at every depth. Its planar rectangle bounds the
        // covered surface only when the local z axis leaves surface xy/w unchanged.
        let transformed = if transform == 0 {
            Some(local)
        } else if [z[0], z[1], z[3]] == [0.0; 3] {
            transformed_bounds(local, matrix).filter(|&bounds| finite_bounds(bounds))
        } else {
            None
        };
        let rect = transformed.map_or(parent.rect, |bounds| parent.rect.intersection(bounds));
        if rect.is_empty() {
            return ClipState::EMPTY;
        }
        let radii = radii(shape.corners);
        let shaped = radii != [0.0; 4] || transformed.is_none() || !axis_aligned(matrix);
        let inverse = if shaped {
            let Some(rows) = clip_inverse_rows(matrix) else {
                return ClipState::EMPTY;
            };
            rows
        } else {
            [[0.0; 4]; 3]
        };
        // The head holds the cumulative rectangle. Ancestors contribute only contour tests.
        self.clip_records.push(ClipRecord {
            gpu: GpuClip {
                rect: rect.as_array(),
                bounds: shape.bounds,
                inverse,
                radii,
                meta: [parent.shaped_chain, u32::from(shaped), 0, 0],
            },
            packed: 0,
        });
        let chain = self.clip_records.len() as u32;
        ClipState {
            rect,
            chain,
            shaped_chain: if shaped { chain } else { parent.shaped_chain },
        }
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

    #[inline]
    pub(super) fn materialize_clip(&mut self, chain: u32) -> u32 {
        if chain == 0 {
            return 0;
        }
        let start = self.gpu_clips.len();
        let mut index = chain;
        while index != 0 {
            let record = &mut self.clip_records[(index - 1) as usize];
            if record.packed != 0 {
                break;
            }
            self.gpu_clips.push(record.gpu);
            record.packed = self.gpu_clips.len() as u32;
            index = record.gpu.meta[0];
        }
        for clip in &mut self.gpu_clips[start..] {
            if let Some(parent) = clip.meta[0].checked_sub(1) {
                clip.meta[0] = self.clip_records[parent as usize].packed;
            }
        }
        self.clip_records[(chain - 1) as usize].packed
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
    let [x, y, ..] = matrix;
    affine_xy(matrix) && (x[1] == 0.0 && y[0] == 0.0 || x[0] == 0.0 && y[1] == 0.0)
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
