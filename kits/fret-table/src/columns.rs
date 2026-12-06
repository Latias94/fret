use std::{collections::HashMap, ops::Range};

use fret_base::{ScrollAlign, ScrollAnchor, SegmentTree, SizeModel, VirtualAxis};
use serde::{Deserialize, Serialize};

use crate::{ColumnKey, TableError, finite, reveal_insets};

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColumnPin {
    Left,
    #[default]
    None,
    Right,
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
    indices: HashMap<ColumnKey, usize>,
    order: Vec<usize>,
    ranks: Vec<Option<usize>>,
    left_count: usize,
    center_end: usize,
    left_width: f64,
    right_width: f64,
    center: VirtualAxis,
    pending_sizes: HashMap<usize, f64>,
    scroll: Option<f64>,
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

    pub fn adjacent(&self, rank: usize, forward: bool) -> &ColumnKey {
        let index = if forward {
            (rank + 1).min(self.order.len() - 1)
        } else {
            rank.saturating_sub(1)
        };
        &self.defs[self.order[index]].key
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
        reveal_insets(
            &self.center,
            scroll,
            viewport,
            [clip.start, viewport - clip.end],
            |offset, viewport, [leading, trailing]| {
                self.center.scroll_to_band_with_insets(
                    rank - self.left_count,
                    ScrollAlign::Nearest,
                    offset,
                    viewport,
                    leading,
                    trailing,
                )
            },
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
    }

    fn update_pin_sizes(&mut self) {
        let width = |indices: &[usize]| indices.iter().map(|&i| f64::from(self.defs[i].size)).sum();
        self.left_width = width(&self.order[..self.left_count]);
        self.right_width = width(&self.order[self.center_end..]);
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
        for slot in previous.min(index)..=previous.max(index) {
            self.indices.insert(self.defs[slot].key.clone(), slot);
        }
        self.rebuild_order();
        true
    }

    fn center_clip(&self, width: f64) -> Range<f64> {
        let left_end = self.left_width.min(width);
        // Left columns take precedence if the pinned regions fill the viewport.
        left_end..(width - self.right_width).max(left_end)
    }

    fn apply_pending_sizes(&mut self) {
        for (index, size) in self.pending_sizes.drain() {
            self.center.resize(index, size);
        }
    }

    pub fn window(&mut self, width: f64, scroll: f64, overscan: usize) -> ColumnWindow {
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
                x,
                width,
                visible: plan.visible.contains(&band),
            });
            x += width;
        }
        self.pinned(
            &mut columns,
            self.center_end..self.order.len(),
            width - self.right_width,
            clip.end..width,
        );
        ColumnWindow {
            columns,
            clip,
            scroll,
            total: self.left_width + self.center.total_size() + self.right_width,
            count: self.order.len(),
        }
    }

    pub fn offscreen_column(&self, key: &str, left: f64, scroll: f64) -> Option<VisibleColumn> {
        let index = self.rank(key)?;
        let band = index.checked_sub(self.left_count)?;
        let column = self
            .get(key)
            .filter(|column| column.pin == ColumnPin::None)?;
        Some(VisibleColumn {
            key: column.key.clone(),
            index,
            pin: column.pin,
            x: left + self.center.prefix(band) - scroll,
            width: f64::from(column.size),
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

#[derive(Debug)]
pub(crate) struct ColumnWindow {
    pub columns: Vec<VisibleColumn>,
    pub clip: Range<f64>,
    pub scroll: f64,
    pub total: f64,
    pub count: usize,
}
