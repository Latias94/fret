//! Retain clip chains in their own storage buffer, materializing only referenced clips.

use bytemuck::{Pod, Zeroable};
use fret_render::{ClipBox, ClipContour, Corners, Homography2d, Rect};

use super::{
    Bounds, Geometry, GpuAdmissionResource, IDENTITY, Matrix, RenderError, affine_xy,
    snap::{planar_affine, projected_bounds, transformed_bounds},
};

const POLYGON: u32 = 1 << 4;
const PLANAR: u32 = 1 << 5;

#[derive(Debug, Clone, Copy)]
pub(super) struct ClipState {
    pub(super) rect: Bounds,
    pub(super) chain: u32,
    pub(super) shaped_chain: u32,
    pub(super) path_depth: u32,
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
            path_depth: 0,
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
    // Parent, shaped/clip-x/clip-y/elliptical bits, and packed left/right, top/bottom insets.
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
        shape: ClipContour<'_>,
        transform: usize,
        screen_scale: Option<f32>,
        max_paths: u32,
    ) -> Result<ClipState, RenderError> {
        let [clip_x, clip_y] = shape.axes;
        if !clip_x && !clip_y {
            return Ok(parent);
        }
        if parent.rect.is_empty()
            || shape.is_empty()
            || !finite_bounds(Bounds::from_rect(shape.bounds))
        {
            return Ok(ClipState::EMPTY);
        }
        let matrix = self.transforms[transform];
        let [_, _, z, _] = matrix;
        let polygon = shape.polygon();
        let planar = screen_scale.is_some();
        let transformed = if planar || [z[0], z[1], z[3]] == [0.0; 3] {
            if let Some(polygon) = polygon {
                projected_bounds(polygon.vertices().iter().copied(), matrix)
            } else if let Some(affine) = planar_affine(matrix) {
                Some(Bounds::from_rect(shape.coarse_bounds(affine)))
            } else if shape.axes == [true; 2] {
                transformed_bounds(Bounds::from_rect(shape.bounds), matrix)
            } else {
                None
            }
        } else {
            None
        }
        .filter(|&bounds| finite_bounds(bounds));
        let radii = shape.radii;
        let shaped = polygon.is_some()
            || radii != [0.0; 4]
            || transformed.is_none()
            || !axis_aligned(matrix);
        let transformed = if shaped {
            transformed.zip(screen_scale).map(|(bounds, scale)| {
                let pad = scale.recip();
                Bounds {
                    min: bounds.min.map(|edge| edge - pad),
                    max: bounds.max.map(|edge| edge + pad),
                }
            })
        } else {
            transformed
        };
        let rect = transformed.map_or(parent.rect, |bounds| parent.rect.intersection(bounds));
        if rect.is_empty() {
            return Ok(ClipState::EMPTY);
        }
        let inverse = if shaped {
            let Some(rows) = clip_inverse_rows(matrix, planar) else {
                return Ok(ClipState::EMPTY);
            };
            rows
        } else {
            [[0.0; 4]; 3]
        };
        let path_depth = parent.path_depth + u32::from(polygon.is_some() || radii != [0.0; 4]);
        GpuAdmissionResource::ClipPaths.check(u64::from(path_depth), max_paths)?;
        let mut shaped_parent = parent.shaped_chain;
        if let Some(outer) = shape.outer_boundary() {
            self.clip_records.push(ClipRecord {
                gpu: GpuClip {
                    rect: rect.as_array(),
                    bounds: outer.bounds,
                    inverse,
                    radii: outer.radii,
                    meta: [shaped_parent, 0b111 | (u32::from(planar) * PLANAR), 0, 0],
                },
                packed: 0,
            });
            shaped_parent = self.clip_records.len() as u32;
        }
        let (kind, data) = if let Some(polygon) = polygon {
            let planes = polygon.planes();
            let mut floats = [0.0; 24];
            floats[..planes.len() * 3].copy_from_slice(planes.as_flattened());
            let [rect, bounds, inverse_x, inverse_y, inverse_w, radii] = bytemuck::cast(floats);
            self.polygon_planes.push(GpuClip {
                rect,
                bounds: bytemuck::cast(bounds),
                inverse: [inverse_x, inverse_y, inverse_w],
                radii,
                meta: [0; 4],
            });
            (
                POLYGON,
                [self.polygon_planes.len() as u32, planes.len() as u32],
            )
        } else {
            (u32::from(shape.is_elliptical()) << 3, shape.insets)
        };
        // The head holds the cumulative rectangle. Ancestors contribute only contour tests.
        self.clip_records.push(ClipRecord {
            gpu: GpuClip {
                rect: rect.as_array(),
                bounds: shape.bounds,
                inverse,
                radii,
                meta: [
                    shaped_parent,
                    u32::from(shaped)
                        | (u32::from(clip_x) << 1)
                        | (u32::from(clip_y) << 2)
                        | (u32::from(planar) * PLANAR)
                        | kind,
                    data[0],
                    data[1],
                ],
            },
            packed: 0,
        });
        let chain = self.clip_records.len() as u32;
        Ok(ClipState {
            rect,
            chain,
            shaped_chain: if shaped { chain } else { parent.shaped_chain },
            path_depth,
        })
    }

    pub(super) fn texture_clip(
        &mut self,
        parent: ClipState,
        bounds: Rect,
        corners: Corners,
        transform: usize,
        screen_scale: Option<f32>,
        max_paths: u32,
    ) -> Result<ClipState, RenderError> {
        if corners == Corners::default() {
            return Ok(parent);
        }
        self.clip_shape(
            parent,
            ClipBox::new(bounds, corners).resolve(None),
            transform,
            screen_scale,
            max_paths,
        )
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
            let mut gpu = record.gpu;
            if gpu.meta[1] & POLYGON != 0 {
                self.gpu_clips
                    .push(self.polygon_planes[(gpu.meta[2] - 1) as usize]);
                gpu.meta[2] = self.gpu_clips.len() as u32;
            }
            self.gpu_clips.push(gpu);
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

fn axis_aligned(matrix: Matrix) -> bool {
    let [x, y, ..] = matrix;
    affine_xy(matrix) && (x[1] == 0.0 && y[0] == 0.0 || x[0] == 0.0 && y[1] == 0.0)
}

fn clip_inverse_rows(mut matrix: Matrix, planar: bool) -> Option<[[f32; 4]; 3]> {
    if matrix == IDENTITY {
        return Some([IDENTITY[0], IDENTITY[1], IDENTITY[3]]);
    }
    if planar {
        let [x, y, offset] = Homography2d::from_mat4_z0(matrix).inverse()?.0;
        return Some(std::array::from_fn(|row| {
            [x[row], y[row], 0.0, offset[row]]
        }));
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

#[cfg(test)]
mod tests {
    use super::*;
    use fret_render::ClipPolygon;

    #[test]
    fn w2a_polygon_payload_preserves_the_box_and_clip_handle_abi() {
        let polygon = ClipPolygon::new(&[
            [6.0, 4.0],
            [10.0, 4.0],
            [12.0, 6.0],
            [12.0, 10.0],
            [10.0, 12.0],
            [6.0, 12.0],
            [4.0, 10.0],
            [4.0, 6.0],
        ])
        .unwrap();
        let mut geometry = Geometry::default();
        geometry.transforms.push(IDENTITY);
        let root = ClipState::new(Bounds::from_rect(Rect::new(0.0, 0.0, 32.0, 32.0)));
        let box_contour =
            ClipBox::new(Rect::new(0.0, 0.0, 24.0, 24.0), Corners::all(3.0)).resolve(None);
        let parent = geometry
            .clip_shape(root, box_contour, 0, Some(2.0), u32::MAX)
            .unwrap();
        let child = geometry
            .clip_shape(parent, polygon.contour(), 0, Some(2.0), u32::MAX)
            .unwrap();
        assert!(geometry.gpu_clips.is_empty());
        assert_eq!(child.rect.as_array(), [3.5, 3.5, 12.5, 12.5]);

        let box_handle = geometry.materialize_clip(parent.chain);
        let polygon_handle = geometry.materialize_clip(child.chain);
        assert_eq!(geometry.materialize_clip(child.chain), polygon_handle);
        assert_eq!(geometry.gpu_clips.len(), 3);
        assert_eq!(size_of::<GpuClip>(), 112);
        assert_eq!(box_handle, 1);
        let gpu = geometry.gpu_clips[(polygon_handle - 1) as usize];
        assert_eq!(gpu.meta[0], box_handle);
        assert_eq!(gpu.meta[1] & (POLYGON | PLANAR), POLYGON | PLANAR);
        assert_eq!(gpu.meta[3], 8);
        let data = &geometry.gpu_clips[(gpu.meta[2] - 1) as usize];
        let data: &[f32] = bytemuck::cast_slice(std::slice::from_ref(data));
        assert_eq!(&data[..24], polygon.planes().as_flattened());
    }

    #[test]
    fn w2a_screen_contours_use_the_ancestor_plane_not_the_descendant_z() {
        let matrix = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.8, 0.6, 0.0],
            [0.0, -0.6, 0.8, 0.0],
            [10.0, 12.0, 4.0, 1.0],
        ];
        let bounds = Rect::new(0.0, 3.0, 20.0, 10.0);
        let box_clip = ClipBox::new(bounds, Corners::all(1.0)).resolve(None);
        let polygon = ClipPolygon::new(&[[0.0, 3.0], [20.0, 3.0], [10.0, 13.0]]).unwrap();
        let mut geometry = Geometry::default();
        geometry.transforms.extend([IDENTITY, matrix]);
        let root = ClipState::new(Bounds::from_rect(Rect::new(0.0, 0.0, 64.0, 64.0)));
        let position = [20.0, 14.0, 18.0, 1.0];
        let surface = [position[0], position[1]];
        let expected = Homography2d::from_mat4_z0(matrix)
            .unproject(surface)
            .unwrap();
        let point = |rows: [[f32; 4]; 3]| {
            let [x, y, w] = rows.map(|row| {
                row.into_iter()
                    .zip(position)
                    .map(|(lhs, rhs)| lhs * rhs)
                    .sum::<f32>()
            });
            [x / w, y / w]
        };
        let in_world = point(clip_inverse_rows(matrix, false).unwrap());
        for contour in [box_clip, polygon.contour()] {
            let clip = geometry
                .clip_shape(root, contour, 1, Some(1.0), u32::MAX)
                .unwrap();
            let rows = geometry.clip_records[(clip.chain - 1) as usize].gpu.inverse;
            assert!(rows.iter().all(|row| row[2] == 0.0));
            let local = point(rows);
            assert!((local[0] - expected[0]).abs() < 1e-5 && (local[1] - expected[1]).abs() < 1e-5);
            assert!(!contour.contains(local));
            assert!(contour.contains(in_world));
        }
    }
}
