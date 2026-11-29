use std::ops::Range;

use fret_widgets::virtual_list::{ScrollAnchor, SegmentTree, SizeModel, StickyHeader, VirtualAxis};
use virtualizer::{VirtualRange, VirtualizerOptions};
use virtualizer_adapter::Controller;

use crate::GridError;

// Upstream sizes are u32. Its prefixes must also round-trip through our f64 coordinates.
const EXACT_INTEGER_LIMIT: f64 = (1u64 << 53) as f64;

#[derive(Debug)]
pub(crate) struct Axis {
    fret: VirtualAxis,
    upstream: Option<Controller<u64>>,
    bands: usize,
    lanes: usize,
}

#[derive(Debug)]
pub(crate) struct Window {
    pub visible: Range<usize>,
    pub overscanned: Range<usize>,
    pub extras: Vec<usize>,
    pub sticky: Option<StickyHeader>,
}

impl Axis {
    pub fn uniform(count: usize, lanes: usize, size: f64) -> Result<Self, GridError> {
        let fret = VirtualAxis::new(count, lanes, SizeModel::Uniform(size))
            .ok_or(GridError::InvalidSize)?;
        Ok(Self {
            fret,
            upstream: None,
            bands: count.div_ceil(lanes),
            lanes,
        })
    }

    pub fn variable(sizes: Vec<f64>, use_upstream: bool) -> Result<Self, GridError> {
        let bands = sizes.len();
        let integer_sizes = use_upstream
            .then(|| {
                sizes
                    .iter()
                    .copied()
                    .map(integer_size)
                    .collect::<Option<Vec<_>>>()
            })
            .flatten();
        let sizes = SegmentTree::new(sizes).ok_or(GridError::InvalidSize)?;
        let fret =
            VirtualAxis::new(bands, 1, SizeModel::Variable(sizes)).ok_or(GridError::InvalidSize)?;
        let upstream = integer_sizes
            .filter(|_| fret.total_size() < EXACT_INTEGER_LIMIT)
            .map(|sizes| {
                Controller::new(VirtualizerOptions::new(bands, move |index| sizes[index]))
            });
        Ok(Self {
            fret,
            upstream,
            bands,
            lanes: 1,
        })
    }

    pub fn len(&self) -> usize {
        self.bands
    }

    pub fn total(&self) -> f64 {
        self.fret.total_size()
    }

    pub fn prefix(&self, band: usize) -> f64 {
        self.upstream.as_ref().map_or_else(
            || self.fret.prefix(band),
            |up| {
                up.virtualizer()
                    .item_start(band)
                    .unwrap_or_else(|| up.virtualizer().total_size()) as f64
            },
        )
    }

    fn lookup(&self, offset: f64) -> usize {
        if let Some(up) = &self.upstream {
            // All band boundaries are integers. Upstream clamps out-of-range offsets to
            // the last item, whereas the half-open grid interval ends at `bands`.
            if offset >= self.total() {
                self.bands
            } else {
                up.virtualizer()
                    .index_at_offset(offset as u64)
                    .unwrap_or(self.bands)
            }
        } else {
            self.fret.lookup(offset)
        }
    }

    pub fn overlapping(&self, start: f64, end: f64) -> Range<usize> {
        let start = start.max(0.0);
        let end = end.min(self.total());
        if end <= start {
            return 0..0;
        }
        let last = self.lookup(end);
        self.lookup(start)..last + usize::from(self.prefix(last) < end)
    }

    pub fn plan(
        &self,
        scroll: f64,
        viewport: f64,
        anchor: ScrollAnchor,
        overscan: usize,
        headers: &[usize],
        pins: &[usize],
    ) -> Window {
        if let Some(up) = &self.upstream
            && let Some(viewport) = integer_size(viewport)
            && scroll.fract() == 0.0
            && anchor == ScrollAnchor::Start
            && headers.is_empty()
            && pins.is_empty()
        {
            let VirtualRange {
                start_index,
                end_index,
            } = up.virtualizer().visible_range_for(scroll as u64, viewport);
            let visible = start_index..end_index;
            let overscanned = if visible.is_empty() {
                visible.clone()
            } else {
                start_index.saturating_sub(overscan)
                    ..end_index.saturating_add(overscan).min(self.bands)
            };
            return Window {
                visible,
                overscanned,
                extras: Vec::new(),
                sticky: None,
            };
        }

        let frame = self.fret.begin_frame(scroll, viewport, anchor);
        let pins: Vec<_> = pins
            .iter()
            .copied()
            .filter(|&band| band < self.bands)
            .map(|band| band * self.lanes)
            .collect();
        let plan = self.fret.plan(&frame, overscan, headers, &pins);
        let bands =
            |range: Range<usize>| range.start.div_ceil(self.lanes)..range.end.div_ceil(self.lanes);
        let mut extras: Vec<_> = plan
            .pinned_indices
            .into_iter()
            .map(|i| i / self.lanes)
            .collect();
        extras.sort_unstable();
        Window {
            visible: bands(plan.visible),
            overscanned: bands(plan.window),
            extras,
            sticky: plan.sticky,
        }
    }

    pub fn resize(
        &mut self,
        band: usize,
        size: f64,
        scroll: f64,
        viewport: f64,
        anchor: ScrollAnchor,
    ) -> Result<f64, GridError> {
        if band >= self.bands {
            return Err(GridError::OutOfBounds);
        }
        let frame = self.fret.begin_frame(scroll, viewport, anchor);
        self.fret.resize(band, size).ok_or(GridError::InvalidSize)?;

        if let Some(up) = &mut self.upstream {
            if let Some(size) =
                integer_size(size).filter(|_| self.fret.total_size() < EXACT_INTEGER_LIMIT)
            {
                let captured = if let Some(viewport) = integer_size(viewport)
                    && anchor == ScrollAnchor::Start
                    && scroll.fract() == 0.0
                {
                    up.virtualizer_mut()
                        .set_viewport_and_scroll_clamped(viewport, scroll as u64);
                    up.capture_first_visible_anchor()
                } else {
                    None
                };
                up.virtualizer_mut().measure_unadjusted(band, size);
                if let Some(mut captured) = captured {
                    if captured.key == band as u64 {
                        captured.offset_in_viewport =
                            captured.offset_in_viewport.min(u64::from(size));
                    }
                    up.apply_anchor(&captured, |key| Some(*key as usize));
                    return Ok(up.virtualizer().scroll_offset() as f64);
                }
            } else {
                self.upstream = None;
            }
        }

        Ok(self.fret.plan(&frame, 0, &[], &[]).scroll_offset)
    }
}

fn integer_size(size: f64) -> Option<u32> {
    (size >= 1.0 && size <= f64::from(u32::MAX) && size.fract() == 0.0).then_some(size as u32)
}
