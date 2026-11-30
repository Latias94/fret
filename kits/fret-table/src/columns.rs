use std::{collections::HashMap, ops::Range};

use fret_widgets::virtual_list::{ScrollAnchor, SegmentTree, SizeModel, VirtualAxis};
use virtualizer::{Virtualizer, VirtualizerOptions};

use crate::{ColumnKey, TableError, finite};

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum ColumnPin {
    Left,
    #[default]
    None,
    Right,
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

// The integer route retains exact coordinates at the f64 viewport boundary.
const MAX_EXACT_OFFSET: u64 = 1 << 53;

#[derive(Debug)]
enum CenterAxis {
    Integer(Box<Virtualizer>),
    Fractional(VirtualAxis),
}

impl CenterAxis {
    fn new(widths: Vec<f64>) -> Self {
        let integers: Option<Vec<u32>> = widths.iter().copied().map(integer_width).collect();
        if let Some(integers) = integers
            && integers
                .iter()
                .try_fold(0_u64, |sum, &width| sum.checked_add(u64::from(width)))
                .is_some_and(|sum| sum <= MAX_EXACT_OFFSET)
        {
            let options = VirtualizerOptions::new(integers.len(), move |index| integers[index]);
            return Self::Integer(Box::new(Virtualizer::new(options)));
        }
        let len = widths.len();
        // Positive finite f32 sizes and an addressable column count always sum to a finite f64.
        let sizes = SegmentTree::new(widths).expect("validated column widths");
        Self::Fractional(
            VirtualAxis::new(len, 1, SizeModel::Variable(sizes)).expect("one band per column"),
        )
    }

    fn total(&self) -> f64 {
        match self {
            Self::Integer(axis) => axis.total_size() as f64,
            Self::Fractional(axis) => axis.total_size(),
        }
    }

    fn start(&self, index: usize) -> f64 {
        match self {
            Self::Integer(axis) => {
                axis.item_start(index).unwrap_or_else(|| axis.total_size()) as f64
            }
            Self::Fractional(axis) => axis.prefix(index),
        }
    }

    /// Returns false when this update needs a different geometry representation.
    fn resize(&mut self, index: usize, old: f64, new: f64) -> bool {
        match self {
            Self::Integer(axis) => {
                let Some(width) = integer_width(new) else {
                    return false;
                };
                if axis.total_size() - old as u64 + u64::from(width) > MAX_EXACT_OFFSET {
                    return false;
                }
                axis.measure_unadjusted(index, width);
                true
            }
            Self::Fractional(axis) => {
                if integer_width(old).is_none() && integer_width(new).is_some() {
                    return false;
                }
                axis.resize(index, new).is_some()
            }
        }
    }

    fn window(
        &self,
        viewport: f64,
        scroll: f64,
        overscan: usize,
    ) -> (Range<usize>, Range<usize>, f64) {
        match self {
            Self::Integer(axis) => {
                let total = axis.total_size() as f64;
                let scroll = scroll.clamp(0.0, (total - viewport).max(0.0));
                let end = (scroll + viewport).min(total);
                let start = axis.index_at_offset(scroll as u64).unwrap_or(axis.count());
                if end <= scroll {
                    return (start..start, start..start, scroll);
                }
                // Intersect integer bands with a fractional half-open viewport.
                let last = axis.index_at_offset(end.ceil() as u64 - 1);
                let past = last.map_or(axis.count(), |i| i + 1);
                (
                    start..past,
                    start.saturating_sub(overscan)..past.saturating_add(overscan).min(axis.count()),
                    scroll,
                )
            }
            Self::Fractional(axis) => {
                let frame = axis.begin_frame(scroll, viewport, ScrollAnchor::Start);
                let plan = axis.plan(&frame, overscan, &[], &[]);
                (plan.visible, plan.window, plan.scroll_offset)
            }
        }
    }
}

fn integer_width(width: f64) -> Option<u32> {
    (width <= f64::from(u32::MAX) && width.fract() == 0.0).then_some(width as u32)
}

#[derive(Debug)]
pub(crate) struct Columns {
    defs: Vec<ColumnDef>,
    indices: HashMap<ColumnKey, usize>,
    order: Vec<usize>,
    ranks: Vec<Option<usize>>,
    left_count: usize,
    center_end: usize,
    left_width: f64,
    right_width: f64,
    center: CenterAxis,
}

impl Default for Columns {
    fn default() -> Self {
        Self {
            defs: Vec::new(),
            indices: HashMap::new(),
            order: Vec::new(),
            ranks: Vec::new(),
            left_count: 0,
            center_end: 0,
            left_width: 0.0,
            right_width: 0.0,
            center: CenterAxis::new(Vec::new()),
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

    pub fn rank(&self, key: &str) -> Option<usize> {
        self.ranks[*self.indices.get(key)?]
    }

    pub fn keys(&self, range: Range<usize>) -> impl Iterator<Item = &ColumnKey> {
        self.order[range].iter().map(|&i| &self.defs[i].key)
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
        let old = std::mem::replace(&mut col.size, size);
        if let Some(rank) = self.ranks[i] {
            match col.pin {
                ColumnPin::Left | ColumnPin::Right => self.update_pin_sizes(),
                ColumnPin::None => {
                    if !self
                        .center
                        .resize(rank - self.left_count, f64::from(old), f64::from(size))
                    {
                        self.rebuild_center();
                    }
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
    }

    fn update_pin_sizes(&mut self) {
        let width = |indices: &[usize]| indices.iter().map(|&i| f64::from(self.defs[i].size)).sum();
        self.left_width = width(&self.order[..self.left_count]);
        self.right_width = width(&self.order[self.center_end..]);
    }

    fn rebuild_center(&mut self) {
        self.center = CenterAxis::new(
            self.order[self.left_count..self.center_end]
                .iter()
                .map(|&i| f64::from(self.defs[i].size))
                .collect(),
        );
    }

    pub fn window(&self, width: f64, scroll: f64, overscan: usize) -> ColumnWindow {
        let left_end = self.left_width.min(width);
        let right_start = (width - self.right_width).max(left_end);
        let clip = left_end..right_start;
        // Left columns take precedence if the pinned regions fill the viewport.
        let mut columns = Vec::new();
        self.pinned(&mut columns, 0..self.left_count, 0.0, 0.0..left_end);
        let (visible, window, scroll) =
            self.center
                .window(clip.end - clip.start, finite(scroll), overscan);
        for band in window {
            let index = self.left_count + band;
            let column = &self.defs[self.order[index]];
            columns.push(VisibleColumn {
                key: column.key.clone(),
                index,
                pin: column.pin,
                x: clip.start + self.center.start(band) - scroll,
                width: f64::from(column.size),
                visible: visible.contains(&band),
            });
        }
        self.pinned(
            &mut columns,
            self.center_end..self.order.len(),
            width - self.right_width,
            right_start..width,
        );
        ColumnWindow {
            columns,
            clip,
            scroll,
            total: self.left_width + self.center.total() + self.right_width,
            count: self.order.len(),
        }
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

#[derive(Debug)]
pub(crate) struct ColumnWindow {
    pub columns: Vec<VisibleColumn>,
    pub clip: Range<f64>,
    pub scroll: f64,
    pub total: f64,
    pub count: usize,
}
