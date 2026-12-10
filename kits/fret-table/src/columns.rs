use std::{collections::HashMap, ops::Range};

use fret_base::{ScrollAlign, ScrollAnchor, SegmentTree, SizeModel, VirtualAxis};
use serde::{Deserialize, Serialize};

use crate::headers::{HeaderSpan, group_paths, header_spans, retain_leaves};
use crate::{ColumnGroup, ColumnKey, HeaderCell, HeaderRow, TableError, finite};
use fret_core::{TransactionId, input::DropZone, layout::Direction};

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColumnPin {
    Left,
    #[default]
    None,
    Right,
}

/// A single keyed column drop, committed within the source pin region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableColumnMove {
    pub source: ColumnKey,
    pub target: ColumnKey,
    pub zone: DropZone,
}

/// Author-order indices before and after one committed column drag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnOrderChange {
    pub column: ColumnKey,
    pub from: usize,
    pub to: usize,
}

/// Persisted presentation state; application definitions still own resize bounds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnState {
    pub key: String,
    pub size: f32,
    pub visible: bool,
    pub pin: ColumnPin,
}

/// Sizes are logical pixels. A new definition is clamped to its inclusive bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnDef {
    pub key: ColumnKey,
    pub size: f32,
    pub min_size: f32,
    pub max_size: f32,
    pub visible: bool,
    pub pin: ColumnPin,
}

impl ColumnDef {
    pub fn new(key: impl Into<ColumnKey>, size: f32) -> Self {
        Self {
            key: key.into(),
            size,
            min_size: 1.0,
            max_size: f32::MAX,
            visible: true,
            pin: ColumnPin::None,
        }
    }
}

/// One column in the virtual window, positioned relative to the viewport's left edge.
#[derive(Debug, Clone, PartialEq)]
pub struct VisibleColumn {
    pub key: ColumnKey,
    /// Zero-based index in the full visible column order, including pinned columns.
    pub index: usize,
    pub pin: ColumnPin,
    pub x: f64,
    pub width: f64,
    /// False for overscanned columns and fully clipped pinned columns.
    pub visible: bool,
}

pub(crate) fn variable_axis(sizes: Vec<f64>) -> VirtualAxis {
    let count = sizes.len();
    let sizes = SegmentTree::new(sizes).expect("validated positive finite f32 sizes");
    VirtualAxis::new(count, 1, SizeModel::Variable(sizes)).expect("one size per band")
}

#[derive(Debug)]
pub(crate) struct Columns {
    defs: Vec<ColumnDef>,
    revisions: Vec<TransactionId>,
    indices: HashMap<ColumnKey, usize>,
    order: Vec<usize>,
    ranks: Vec<Option<usize>>,
    left_count: usize,
    center_end: usize,
    left: VirtualAxis,
    right: VirtualAxis,
    groups: Vec<ColumnGroup>,
    headers: Vec<Vec<HeaderSpan>>,
    center: VirtualAxis,
    pending_sizes: HashMap<usize, f64>,
    scroll: Option<f64>,
}

impl Default for Columns {
    fn default() -> Self {
        Self {
            defs: Vec::new(),
            revisions: Vec::new(),
            indices: HashMap::new(),
            order: Vec::new(),
            ranks: Vec::new(),
            left_count: 0,
            center_end: 0,
            left: variable_axis(Vec::new()),
            right: variable_axis(Vec::new()),
            groups: Vec::new(),
            headers: Vec::new(),
            center: variable_axis(Vec::new()),
            pending_sizes: HashMap::new(),
            scroll: None,
        }
    }
}

impl Columns {
    pub fn new(mut defs: Vec<ColumnDef>) -> Result<Self, TableError> {
        let mut indices = HashMap::with_capacity(defs.len());
        for (index, column) in defs.iter_mut().enumerate() {
            if indices.insert(column.key.clone(), index).is_some() {
                return Err(TableError::DuplicateColumn(column.key.clone()));
            }
            if !(column.size.is_finite()
                && column.min_size.is_finite()
                && column.max_size.is_finite()
                && column.min_size > 0.0
                && column.max_size >= column.min_size)
            {
                return Err(TableError::InvalidColumnSize(column.key.clone()));
            }
            column.size = column.size.clamp(column.min_size, column.max_size);
        }
        let mut this = Self {
            revisions: vec![TransactionId::allocate(); defs.len()],
            defs,
            indices,
            ..Self::default()
        };
        this.rebuild_order();
        Ok(this)
    }

    pub fn definitions(&self) -> &[ColumnDef] {
        &self.defs
    }

    pub fn get(&self, key: &str) -> Option<&ColumnDef> {
        self.indices.get(key).map(|&i| &self.defs[i])
    }

    pub fn revision(&self, key: &str) -> Option<TransactionId> {
        self.indices.get(key).map(|&i| self.revisions[i])
    }

    pub fn revise(&mut self, key: &str) {
        if let Some(&i) = self.indices.get(key) {
            self.revisions[i] = TransactionId::allocate();
        }
    }

    pub fn set_groups(&mut self, groups: Vec<ColumnGroup>) -> Result<(), TableError> {
        let paths = group_paths(&groups, |key| self.indices.contains_key(key))?;
        self.headers = header_spans(
            self.order.iter().map(|&index| {
                let column = &self.defs[index];
                (&column.key, column.pin)
            }),
            &paths,
        );
        self.groups = groups;
        Ok(())
    }

    pub fn retain_groups_from(&mut self, previous: &Self) {
        let mut groups = previous.groups.clone();
        retain_leaves(&mut groups, &|key| self.indices.contains_key(key));
        self.set_groups(groups)
            .expect("pruning preserves valid group paths");
    }

    pub fn rank(&self, key: &str) -> Option<usize> {
        self.ranks[*self.indices.get(key)?]
    }

    pub fn keys(&self, range: Range<usize>) -> impl Iterator<Item = &ColumnKey> {
        self.order[range].iter().map(|&i| &self.defs[i].key)
    }

    pub fn navigation_candidates(
        &self,
        rank: usize,
        forward: bool,
        direction: Direction,
    ) -> impl DoubleEndedIterator<Item = &ColumnKey> + Clone {
        let physical_rank = move |rank| {
            if direction.is_rtl() && (self.left_count..self.center_end).contains(&rank) {
                self.left_count + (self.center_end - 1 - rank)
            } else {
                rank
            }
        };
        let rank = physical_rank(rank);
        let candidates = if forward {
            rank + 1..self.order.len()
        } else {
            0..rank
        };
        candidates.map(move |rank| &self.defs[self.order[physical_rank(rank)]].key)
    }

    pub fn can_reveal(&self, key: &str, viewport: f64) -> bool {
        let Some(rank) = self.rank(key) else {
            return false;
        };
        let clip = self.center_clip(viewport);
        if rank < self.left_count {
            self.left.prefix(rank) < clip.start
        } else if rank < self.center_end {
            !clip.is_empty()
        } else {
            let band = rank - self.center_end;
            clip.end < viewport
                && viewport - self.right.total_size() + self.right.prefix(band + 1) > clip.end
        }
    }

    pub fn reveal(&mut self, key: &str, scroll: f64, viewport: f64) -> f64 {
        let Some(rank) = self
            .rank(key)
            .filter(|&rank| (self.left_count..self.center_end).contains(&rank))
        else {
            return scroll;
        };
        self.apply_pending_sizes();
        let clip = self.center_clip(viewport);
        let visible = (clip.end - clip.start).max(0.0);
        if visible == 0.0 {
            return scroll;
        }
        self.center
            .scroll_to_band_with_insets(
                rank - self.left_count,
                ScrollAlign::Nearest,
                scroll,
                visible,
                0.0,
                0.0,
            )
            .unwrap_or(scroll)
    }

    pub fn set_visible(&mut self, key: &str, visible: bool) -> bool {
        let Some(&i) = self.indices.get(key) else {
            return false;
        };
        if self.defs[i].visible == visible {
            return false;
        }
        self.defs[i].visible = visible;
        self.rebuild_order();
        true
    }

    pub fn set_pin(&mut self, key: &str, pin: ColumnPin) -> bool {
        let Some(&i) = self.indices.get(key) else {
            return false;
        };
        if self.defs[i].pin == pin {
            return false;
        }
        self.defs[i].pin = pin;
        self.rebuild_order();
        true
    }

    pub fn set_size(&mut self, key: &str, size: f64) -> bool {
        let Some(&i) = self.indices.get(key).filter(|_| size.is_finite()) else {
            return false;
        };
        let col = &mut self.defs[i];
        let size = size.clamp(f64::from(col.min_size), f64::from(col.max_size)) as f32;
        if size == col.size {
            return false;
        }
        col.size = size;
        if let Some(rank) = self.ranks[i] {
            match col.pin {
                ColumnPin::Left | ColumnPin::Right => self.update_pin_sizes(),
                ColumnPin::None => {
                    self.pending_sizes
                        .insert(rank - self.left_count, f64::from(size));
                }
            }
        }
        true
    }

    fn rebuild_order(&mut self) {
        self.order.clear();
        self.ranks.clear();
        self.ranks.resize(self.defs.len(), None);
        for pin in [ColumnPin::Left, ColumnPin::None, ColumnPin::Right] {
            for (index, column) in self.defs.iter().enumerate() {
                if column.visible && column.pin == pin {
                    self.ranks[index] = Some(self.order.len());
                    self.order.push(index);
                }
            }
            match pin {
                ColumnPin::Left => self.left_count = self.order.len(),
                ColumnPin::None => self.center_end = self.order.len(),
                ColumnPin::Right => (),
            }
        }
        self.update_pin_sizes();
        self.rebuild_center();
        let paths = group_paths(&self.groups, |key| self.indices.contains_key(key))
            .expect("validated group tree");
        self.headers = header_spans(
            self.order.iter().map(|&index| {
                let column = &self.defs[index];
                (&column.key, column.pin)
            }),
            &paths,
        );
    }

    fn update_pin_sizes(&mut self) {
        let axis = |indices: &[usize]| {
            variable_axis(
                indices
                    .iter()
                    .map(|&i| f64::from(self.defs[i].size))
                    .collect(),
            )
        };
        self.left = axis(&self.order[..self.left_count]);
        self.right = axis(&self.order[self.center_end..]);
    }

    fn rebuild_center(&mut self) {
        self.pending_sizes.clear();
        self.scroll = None;
        self.center = variable_axis(
            self.order[self.left_count..self.center_end]
                .iter()
                .map(|&i| f64::from(self.defs[i].size))
                .collect(),
        );
    }

    pub fn move_column(&mut self, key: &str, index: usize) -> bool {
        let Some(&previous) = self.indices.get(key) else {
            return false;
        };
        if previous == index || index >= self.defs.len() {
            return false;
        }
        let column = self.defs.remove(previous);
        self.defs.insert(index, column);
        let revision = self.revisions.remove(previous);
        self.revisions.insert(index, revision);
        for slot in previous.min(index)..=previous.max(index) {
            self.indices.insert(self.defs[slot].key.clone(), slot);
        }
        self.rebuild_order();
        true
    }

    pub fn relative_move_indices(&self, movement: &TableColumnMove) -> Option<(usize, usize)> {
        let &source = self.indices.get(&movement.source)?;
        let &target = self.indices.get(&movement.target)?;
        if source == target
            || !self.defs[source].visible
            || !self.defs[target].visible
            || self.defs[source].pin != self.defs[target].pin
            || !matches!(movement.zone, DropZone::Before | DropZone::After)
        {
            return None;
        }
        let to =
            target + usize::from(movement.zone == DropZone::After) - usize::from(source < target);
        (source != to).then_some((source, to))
    }

    fn center_clip(&self, width: f64) -> Range<f64> {
        let left_end = self.left.total_size().min(width);
        // Left columns take precedence if the pinned regions fill the viewport.
        left_end..(width - self.right.total_size()).max(left_end)
    }

    fn apply_pending_sizes(&mut self) {
        for (index, size) in self.pending_sizes.drain() {
            self.center.resize(index, size);
        }
    }

    pub fn window(
        &mut self,
        width: f64,
        scroll: f64,
        overscan: usize,
        direction: Direction,
    ) -> ColumnWindow {
        let clip = self.center_clip(width);
        let mut columns = Vec::new();
        self.pinned(&mut columns, 0..self.left_count, 0.0, 0.0..clip.start);
        let scroll = finite(scroll);
        let viewport = clip.end - clip.start;
        let anchor = (self.scroll == Some(scroll)).then(|| {
            self.center
                .begin_frame(scroll, viewport, ScrollAnchor::Start)
        });
        self.apply_pending_sizes();
        let frame = anchor.unwrap_or_else(|| {
            self.center
                .begin_frame(scroll, viewport, ScrollAnchor::Start)
        });
        let plan = self.center.plan(&frame, overscan, &[], &[]);
        let scroll = plan.scroll_offset;
        self.scroll = Some(scroll);
        let mut x = clip.start + self.center.prefix(plan.window.start) - scroll;
        for band in plan.window {
            let index = self.left_count + band;
            let column = &self.defs[self.order[index]];
            let width = f64::from(column.size);
            columns.push(VisibleColumn {
                key: column.key.clone(),
                index,
                pin: column.pin,
                x: center_x(&clip, direction, x, width),
                width,
                visible: viewport > 0.0 && plan.visible.contains(&band),
            });
            x += width;
        }
        self.pinned(
            &mut columns,
            self.center_end..self.order.len(),
            width - self.right.total_size(),
            clip.end..width,
        );
        let header_groups = self.build_header_groups(&columns, width, scroll, &clip, direction);
        ColumnWindow {
            columns,
            header_groups,
            center_content: self.left.total_size()
                ..self.left.total_size() + self.center.total_size(),
            clip,
            scroll,
            total: self.left.total_size() + self.center.total_size() + self.right.total_size(),
            count: self.order.len(),
        }
    }

    fn build_header_groups(
        &self,
        columns: &[VisibleColumn],
        width: f64,
        scroll: f64,
        clip: &Range<f64>,
        direction: Direction,
    ) -> Vec<HeaderRow> {
        let center_columns =
            &columns[self.left_count..columns.len() - (self.order.len() - self.center_end)];
        let center = center_columns
            .first()
            .zip(center_columns.last())
            .map_or(self.left_count..self.left_count, |(first, last)| {
                first.index..last.index + 1
            });
        let regions = [
            (0..self.left_count, 0.0, 0.0..clip.start, &self.left, 0),
            (
                center,
                clip.start - scroll,
                clip.clone(),
                &self.center,
                self.left_count,
            ),
            (
                self.center_end..self.order.len(),
                width - self.right.total_size(),
                clip.end..width,
                &self.right,
                self.center_end,
            ),
        ];
        self.headers
            .iter()
            .enumerate()
            .map(|(depth, spans)| {
                let mut cells = Vec::new();
                for (range, origin, region, axis, first) in &regions {
                    if range.is_empty() {
                        continue;
                    }
                    let start = spans.partition_point(|span| span.columns.end <= range.start);
                    for span in spans[start..]
                        .iter()
                        .take_while(|span| span.columns.start < range.end)
                    {
                        let left = axis.prefix(span.columns.start - first);
                        let right = axis.prefix(span.columns.end - first);
                        let width = right - left;
                        let x = if span.pin == ColumnPin::None {
                            center_x(clip, direction, origin + left, width)
                        } else {
                            origin + left
                        };
                        cells.push(HeaderCell {
                            kind: span.kind.clone(),
                            pin: span.pin,
                            first_column: span.columns.start,
                            col_span: span.columns.len(),
                            row_span: span.row_span,
                            x,
                            width,
                            visible: region.start < region.end
                                && x < region.end
                                && x + width > region.start,
                        });
                    }
                }
                HeaderRow { depth, cells }
            })
            .collect()
    }

    /// Converts a physical content interval into intersecting logical ranks in each pin region.
    pub fn overlapping(&mut self, range: Range<f64>, direction: Direction) -> [Range<usize>; 3] {
        self.apply_pending_sizes();
        let left = self.left.total_size();
        let center = self.center.total_size();
        let center_start = range.start - left;
        let center_end = range.end - left;
        let center_range = if direction.is_rtl() {
            center - center_end..center - center_start
        } else {
            center_start..center_end
        };
        [
            overlapping_bands(&self.left, range.clone(), 0),
            overlapping_bands(&self.center, center_range, self.left_count),
            overlapping_bands(
                &self.right,
                range.start - left - center..range.end - left - center,
                self.center_end,
            ),
        ]
    }

    pub fn offscreen_column(
        &self,
        key: &str,
        clip: &Range<f64>,
        scroll: f64,
        direction: Direction,
    ) -> Option<VisibleColumn> {
        let index = self.rank(key)?;
        let band = index.checked_sub(self.left_count)?;
        let column = self
            .get(key)
            .filter(|column| column.pin == ColumnPin::None)?;
        let width = f64::from(column.size);
        Some(VisibleColumn {
            key: column.key.clone(),
            index,
            pin: column.pin,
            x: center_x(
                clip,
                direction,
                clip.start + self.center.prefix(band) - scroll,
                width,
            ),
            width,
            visible: false,
        })
    }

    fn pinned(
        &self,
        out: &mut Vec<VisibleColumn>,
        indices: Range<usize>,
        mut x: f64,
        clip: Range<f64>,
    ) {
        for index in indices {
            let col = &self.defs[self.order[index]];
            let width = f64::from(col.size);
            out.push(VisibleColumn {
                key: col.key.clone(),
                index,
                pin: col.pin,
                x,
                width,
                visible: clip.start < clip.end && x < clip.end && x + width > clip.start,
            });
            x += width;
        }
    }
}

pub(crate) fn center_x(clip: &Range<f64>, direction: Direction, x: f64, width: f64) -> f64 {
    if direction.is_rtl() {
        clip.start + (clip.end - x) - width
    } else {
        x
    }
}

pub(crate) fn overlapping_bands(
    axis: &VirtualAxis,
    range: Range<f64>,
    first: usize,
) -> Range<usize> {
    let start = range.start.clamp(0.0, axis.total_size());
    let end = range.end.clamp(0.0, axis.total_size());
    if end <= start {
        return first..first;
    }
    let start_band = axis.lookup(start);
    let end_band = axis.lookup(end);
    first + start_band
        ..first + (end_band + usize::from(axis.prefix(end_band) < end)).min(axis.band_count())
}

#[derive(Debug)]
pub(crate) struct ColumnWindow {
    pub columns: Vec<VisibleColumn>,
    pub header_groups: Vec<HeaderRow>,
    pub center_content: Range<f64>,
    pub clip: Range<f64>,
    pub scroll: f64,
    pub total: f64,
    pub count: usize,
}
