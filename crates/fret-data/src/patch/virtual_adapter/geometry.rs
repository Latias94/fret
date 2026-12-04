use fret_render::Rect;
use rustc_hash::FxHashMap;

use super::window::{AdmittedWindow, VirtualAxisWindow};
use super::{VirtualAdapterError, WindowBudget};
use crate::ValueKey;

#[derive(Debug)]
pub(in crate::patch) struct GridGeometry {
    size: [f32; 2],
    row_offsets: FxHashMap<usize, f32>,
    column_offsets: FxHashMap<usize, f32>,
}

impl GridGeometry {
    pub(super) fn new(
        [rows, columns]: [&VirtualAxisWindow; 2],
        size: [f32; 2],
        row_offsets: impl IntoIterator<Item = (usize, f32)>,
        column_offsets: impl IntoIterator<Item = (usize, f32)>,
    ) -> Result<Self, VirtualAdapterError> {
        if !size
            .into_iter()
            .all(|extent| extent.is_finite() && extent > 0.0)
        {
            return Err(VirtualAdapterError::InvalidGeometry);
        }
        Ok(Self {
            size,
            row_offsets: track_offsets(rows.count, row_offsets)?,
            column_offsets: track_offsets(columns.count, column_offsets)?,
        })
    }

    pub(in crate::patch) fn resolve(
        &self,
        [rows, columns]: [&VirtualAxisWindow; 2],
        admitted: &AdmittedWindow,
        budget: WindowBudget,
    ) -> Result<GridPlacement, VirtualAdapterError> {
        let columns_admitted = admitted
            .columns
            .as_deref()
            .ok_or(VirtualAdapterError::Dimensions)?;
        Ok(GridPlacement {
            rows: tracks(
                rows,
                &admitted.rows,
                &self.row_offsets,
                budget.frozen_rows,
                self.size[1],
            )?,
            columns: tracks(
                columns,
                columns_admitted,
                &self.column_offsets,
                budget.frozen_columns,
                self.size[0],
            )?,
        })
    }
}

fn track_offsets(
    count: usize,
    offsets: impl IntoIterator<Item = (usize, f32)>,
) -> Result<FxHashMap<usize, f32>, VirtualAdapterError> {
    let mut tracks = FxHashMap::default();
    for (index, offset) in offsets {
        if index >= count || !offset.is_finite() || tracks.insert(index, offset).is_some() {
            return Err(VirtualAdapterError::InvalidGeometry);
        }
    }
    Ok(tracks)
}

#[derive(Debug, Clone, Copy)]
struct Track {
    start: f32,
    extent: f32,
    clip: [f32; 2],
}

fn tracks(
    axis: &VirtualAxisWindow,
    admitted: &[(usize, ValueKey)],
    offsets: &FxHashMap<usize, f32>,
    frozen: usize,
    viewport_extent: f32,
) -> Result<Vec<Track>, VirtualAdapterError> {
    let frozen_count = admitted.partition_point(|(index, _)| *index < frozen);
    let (frozen, scrolling) = admitted.split_at(frozen_count);
    let mut result = Vec::with_capacity(admitted.len());
    let mut frozen_extent = 0.0;
    let track = |index, start: f32, band: [f32; 2]| {
        let extent = axis
            .size_at(index)
            .ok_or(VirtualAdapterError::InvalidGeometry)?;
        let end = start + extent;
        if !end.is_finite() || end <= start {
            return Err(VirtualAdapterError::InvalidGeometry);
        }
        Ok(Track {
            start,
            extent,
            clip: [band[0].max(start) - start, band[1].min(end) - start],
        })
    };
    for &(index, _) in frozen {
        let placed = track(index, frozen_extent, [0.0, viewport_extent])?;
        frozen_extent += placed.extent;
        result.push(placed);
    }
    let band = [frozen_extent.min(viewport_extent), viewport_extent];
    for &(index, _) in scrolling {
        let offset = offsets
            .get(&index)
            .ok_or(VirtualAdapterError::InvalidGeometry)?;
        result.push(track(index, frozen_extent + offset, band)?);
    }
    Ok(result)
}

#[derive(Debug)]
pub(in crate::patch) struct GridPlacement {
    rows: Vec<Track>,
    columns: Vec<Track>,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::patch) struct CellPlacement {
    pub(in crate::patch) rect: Rect,
    pub(in crate::patch) clip: Option<Rect>,
}

impl GridPlacement {
    pub(in crate::patch) fn cell(&self, row: usize, column: usize) -> CellPlacement {
        let x = self.columns[column];
        let y = self.rows[row];
        let [left, right] = x.clip;
        let [top, bottom] = y.clip;
        CellPlacement {
            rect: Rect::new(x.start, y.start, x.extent, y.extent),
            clip: (left < right && top < bottom)
                .then(|| Rect::new(left, top, right - left, bottom - top)),
        }
    }
}
