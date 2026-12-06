use std::ops::Range;

use fret_base::{
    ReadingAnchor, ScrollAlign, ScrollAnchor, SegmentTree, SizeModel, StickyHeader, VirtualAxis,
    VirtualFocusRequest,
};
use fret_core::UiTree;

use crate::GridError;

#[derive(Debug)]
pub(crate) enum Axis {
    Direct(VirtualAxis),
    Sectioned(FlowRows),
}

#[derive(Debug)]
pub(crate) struct Window {
    pub visible: Range<usize>,
    pub overscanned: Range<usize>,
    pub sticky: Option<StickyHeader>,
}

impl Axis {
    pub fn uniform(bands: usize, size: f64) -> Result<Self, GridError> {
        uniform(bands, size).map(Self::Direct)
    }

    pub fn variable(sizes: Vec<f64>) -> Result<Self, GridError> {
        let bands = sizes.len();
        let sizes = SegmentTree::new(sizes).ok_or(GridError::InvalidSize)?;
        VirtualAxis::new(bands, 1, SizeModel::Variable(sizes))
            .map(Self::Direct)
            .ok_or(GridError::InvalidSize)
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Direct(axis) => axis.item_count(),
            Self::Sectioned(rows) => rows.bands,
        }
    }

    pub fn total(&self) -> f64 {
        self.prefix(self.len())
    }

    pub fn prefix(&self, band: usize) -> f64 {
        match self {
            Self::Direct(axis) => axis.prefix(band),
            Self::Sectioned(rows) => rows.prefix(band),
        }
    }

    pub(crate) fn lookup(&self, offset: f64) -> usize {
        match self {
            Self::Direct(axis) => axis.lookup(offset),
            Self::Sectioned(rows) => rows.lookup(offset),
        }
    }

    pub fn capture<Key>(
        &self,
        offset: f64,
        viewport: f64,
        mode: ScrollAnchor,
        band: usize,
        key: Key,
    ) -> ReadingAnchor<Key> {
        if let Self::Direct(axis) = self {
            return ReadingAnchor::capture(axis, offset, viewport, mode, band, key);
        }
        let limit = (self.total() - viewport).max(0.0);
        ReadingAnchor {
            key,
            index: band,
            within_row_offset: (offset - self.prefix(band)).max(0.0),
            at_tail: mode == ScrollAnchor::End && limit - offset <= 1e-3,
        }
    }

    pub fn restore<Key>(
        &self,
        anchor: &ReadingAnchor<Key>,
        viewport: f64,
        band: Option<usize>,
    ) -> f64 {
        if let Self::Direct(axis) = self {
            return anchor.restore(axis, viewport, band);
        }
        let limit = (self.total() - viewport).max(0.0);
        if anchor.at_tail {
            return limit;
        }
        let Some(last) = self.len().checked_sub(1) else {
            return 0.0;
        };
        let band = band.unwrap_or(anchor.index).min(last);
        (self.prefix(band) + anchor.within_row_offset)
            .min(self.prefix(band + 1))
            .min(limit)
    }

    pub fn overlapping(&self, start: f64, end: f64) -> Range<usize> {
        let start = start.max(0.0);
        let end = end.min(self.total());
        let first = self.lookup(start);
        if end <= start {
            return first..first;
        }
        let last = self.lookup(end);
        first..last + usize::from(self.prefix(last) < end)
    }

    pub fn plan(&self, scroll: f64, viewport: f64, overscan: usize, sticky: bool) -> Window {
        if let Self::Direct(axis) = self {
            let frame = axis.begin_frame(scroll, viewport, ScrollAnchor::Start);
            let plan = axis.plan(&frame, overscan, &[], &[]);
            return Window {
                visible: plan.visible,
                overscanned: plan.window,
                sticky: None,
            };
        }
        let visible = self.overlapping(scroll, scroll + viewport);
        let overscanned = if visible.is_empty() {
            visible.clone()
        } else {
            visible.start.saturating_sub(overscan)
                ..visible.end.saturating_add(overscan).min(self.len())
        };
        let sticky = match self {
            Self::Sectioned(rows) if sticky && !visible.is_empty() => {
                rows.sticky(visible.start, scroll)
            }
            _ => None,
        };
        Window {
            visible,
            overscanned,
            sticky,
        }
    }

    pub fn reveal<K>(
        &self,
        band: usize,
        scroll: f64,
        viewport: f64,
        insets: [f64; 2],
        request: Option<(&UiTree, &VirtualFocusRequest<K>)>,
    ) -> Option<f64> {
        if let Self::Direct(axis) = self {
            return match request {
                Some((tree, request)) => {
                    request.reveal_with_insets(tree, axis, band, scroll, viewport, insets)
                }
                None => axis.scroll_to_index_with_insets(
                    band,
                    ScrollAlign::Nearest,
                    scroll,
                    viewport,
                    insets,
                ),
            };
        }
        if band >= self.len() {
            return None;
        }
        // Sectioned prefixes are in grid content coordinates, including category bands.
        let [leading, trailing] = insets;
        let start = self.prefix(band) - leading;
        let end = self.prefix(band + 1) - viewport + trailing;
        Some(
            scroll
                .clamp(start.min(end), start.max(end))
                .clamp(0.0, (self.total() - viewport).max(0.0)),
        )
    }

    pub fn resize(
        &mut self,
        band: usize,
        size: f64,
        scroll: f64,
        viewport: f64,
        anchor: ScrollAnchor,
    ) -> Result<f64, GridError> {
        let Self::Direct(axis) = self else {
            return Err(GridError::LayoutMismatch);
        };
        if band >= axis.item_count() {
            return Err(GridError::OutOfBounds);
        }
        let frame = axis.begin_frame(scroll, viewport, anchor);
        axis.resize(band, size).ok_or(GridError::InvalidSize)?;
        Ok(axis.plan(&frame, 0, &[], &[]).scroll_offset)
    }
}

fn uniform(bands: usize, size: f64) -> Result<VirtualAxis, GridError> {
    VirtualAxis::new(bands, 1, SizeModel::Uniform(size)).ok_or(GridError::InvalidSize)
}

#[derive(Debug)]
pub(crate) struct FlowRows {
    pub tile: [f64; 2],
    pub header_height: f64,
    pub starts: Vec<SectionStart>,
    headers: Vec<usize>,
    bands: usize,
    extent: f64,
}

#[derive(Debug)]
pub(crate) struct SectionStart {
    pub row: usize,
    pub item: usize,
    offset: f64,
    tile_offset: f64,
    tiles: VirtualAxis,
    header: bool,
}

impl SectionStart {
    fn prefix(&self, band: usize) -> f64 {
        let local = band - self.row;
        if local == 0 {
            self.offset
        } else {
            self.tile_offset + self.tiles.prefix(local - usize::from(self.header))
        }
    }

    fn lookup(&self, offset: f64) -> usize {
        if offset < self.tile_offset {
            return self.row;
        }
        let count = self.tiles.item_count();
        let tile_prefix = |index| self.tile_offset + self.tiles.prefix(index);
        let guess = self.tiles.lookup(offset - self.tile_offset);
        let tile = if tile_prefix(guess) <= offset
            && (guess == count || tile_prefix(guess + 1) > offset)
        {
            guess
        } else {
            let (mut low, mut high) = (0, count);
            while low < high {
                let mid = low + (high - low) / 2;
                if tile_prefix(mid + 1) <= offset {
                    low = mid + 1;
                } else {
                    high = mid;
                }
            }
            low
        };
        self.row + usize::from(self.header) + tile
    }
}

impl FlowRows {
    pub fn new(
        tile: [f64; 2],
        header_height: f64,
        lanes: usize,
        sections: impl ExactSizeIterator<Item = (usize, bool)>,
    ) -> Result<Self, GridError> {
        let mut starts = Vec::with_capacity(sections.len());
        let mut headers = Vec::new();
        let mut bands = 0usize;
        let mut item = 0usize;
        let mut extent = 0.0;
        for (count, header) in sections {
            let rows = count.div_ceil(lanes);
            let tiles = uniform(rows, tile[1])?;
            let tile_offset = if header {
                headers.push(bands);
                extent + header_height
            } else {
                extent
            };
            let end = tile_offset + tiles.total_size();
            if !end.is_finite() {
                return Err(GridError::InvalidSize);
            }
            starts.push(SectionStart {
                row: bands,
                item,
                offset: extent,
                tile_offset,
                tiles,
                header,
            });
            bands = bands
                .checked_add(usize::from(header))
                .and_then(|bands| bands.checked_add(rows))
                .ok_or(GridError::InvalidSize)?;
            item = item.checked_add(count).ok_or(GridError::InvalidSize)?;
            extent = end;
        }
        Ok(Self {
            tile,
            header_height,
            starts,
            headers,
            bands,
            extent,
        })
    }

    pub fn section_at(&self, band: usize) -> Option<usize> {
        (band < self.bands)
            .then(|| self.starts.partition_point(|start| start.row <= band))?
            .checked_sub(1)
    }

    fn prefix(&self, band: usize) -> f64 {
        self.section_at(band)
            .map_or(self.extent, |section| self.starts[section].prefix(band))
    }

    pub fn has_header_before(&self, band: usize) -> bool {
        self.headers.first().is_some_and(|&header| header < band)
    }

    fn lookup(&self, offset: f64) -> usize {
        if offset >= self.extent {
            return self.bands;
        }
        let section = self.starts.partition_point(|start| start.offset <= offset);
        self.starts[section - 1].lookup(offset)
    }

    fn sticky(&self, first: usize, scroll: f64) -> Option<StickyHeader> {
        let next = self.headers.partition_point(|&header| header <= first);
        let index = *self.headers.get(next.checked_sub(1)?)?;
        let offset = self.headers.get(next).map_or(0.0, |&next| {
            let height = self.prefix(index + 1) - self.prefix(index);
            (self.prefix(next) - scroll - height).min(0.0)
        });
        Some(StickyHeader { index, offset })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unequal_headers_use_one_prefix_per_section_even_for_a_billion_tiles() {
        let axis = Axis::Sectioned(
            FlowRows::new(
                [10.0, 2.5],
                1.25,
                2,
                [(0, false), (1_000_000_000, true), (0, true), (3, false)].into_iter(),
            )
            .unwrap(),
        );
        let split = 500_000_001;
        let at = 1_250_000_001.25;
        assert_eq!(axis.len(), split + 3);
        assert_eq!(axis.prefix(split), at);
        assert_eq!(axis.overlapping(at - 0.25, at), split - 1..split);
        assert_eq!(axis.overlapping(at, at + 1.25), split..split + 1);
        assert_eq!(axis.overlapping(at + 1.25, at + 3.75), split + 1..split + 2);
        let pinned = axis.plan(at - 0.25, 1.0, 0, true).sticky.unwrap();
        assert_eq!((pinned.index, pinned.offset), (0, -1.0));
    }
}
