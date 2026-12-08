use std::collections::HashMap;

use fret_base::{ReadingAnchor, ScrollAnchor, VirtualAxis};

use crate::{RowKey, Table, TableRow, TableRowKey, rows::RawRows, rows::RowOrder};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MeasurementRevision {
    content: u64,
    width_typography: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowShape {
    depth: usize,
    has_children: bool,
    expanded: bool,
}

impl From<&TableRow> for RowShape {
    fn from(row: &TableRow) -> Self {
        Self {
            depth: row.depth,
            has_children: row.has_children,
            expanded: row.expanded,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct RowMeasurements {
    sizes: Option<HashMap<TableRowKey, MeasuredRow>>,
    content_revision: u64,
    width_typography_revision: u64,
    viewport_width: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
struct MeasuredRow {
    shape: RowShape,
    height: f32,
    reported: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum MeasurementSource {
    Cells { complete: bool },
    Report,
}

impl RowMeasurements {
    pub(crate) fn has_sizes(&self) -> bool {
        self.sizes.as_ref().is_some_and(|sizes| !sizes.is_empty())
    }

    fn get(&self, row: &TableRow) -> Option<MeasuredRow> {
        let &measurement = self.sizes.as_ref()?.get(&row.key)?;
        (measurement.shape == RowShape::from(row)).then_some(measurement)
    }

    pub(crate) fn retain_unchanged_data(&mut self, old: &RawRows, new: &RawRows) {
        if let Some(sizes) = &mut self.sizes {
            sizes.retain(|key, _| match key {
                TableRowKey::Data(key) => old.get(key) == new.get(key),
                TableRowKey::Group { .. } => false,
            });
        }
    }

    pub(crate) fn projected_order_changed(&mut self) {
        self.content_revision = self.content_revision.wrapping_add(1);
    }

    pub(crate) fn invalidate_content(&mut self) -> bool {
        self.projected_order_changed();
        self.clear_sizes()
    }

    fn clear_sizes(&mut self) -> bool {
        self.sizes.as_mut().is_some_and(|sizes| {
            let changed = !sizes.is_empty();
            sizes.clear();
            changed
        })
    }
}

impl Table {
    /// Enables resident height measurement for mounted cells. `row_height` estimates
    /// unmeasured rows, and an explicit `resize_row` override takes precedence.
    pub fn set_measure_row_heights(&mut self, enabled: bool) {
        if enabled != self.row_measurements.sizes.is_some() {
            self.invalidate_row_measurements();
            self.row_measurements.sizes = enabled.then(HashMap::new);
        }
    }

    /// Invalidates natural sizes after a typography or other external measurement change.
    /// Table viewport width, column width, and column visibility changes do this automatically.
    pub fn invalidate_row_measurements(&mut self) {
        let measurements = &mut self.row_measurements;
        measurements.width_typography_revision =
            measurements.width_typography_revision.wrapping_add(1);
        self.rebuild_axis |= measurements.clear_sizes();
    }

    pub(crate) fn update_measurement_width(&mut self, width: f64) {
        let measurements = &mut self.row_measurements;
        if measurements.sizes.is_some() && measurements.viewport_width.replace(width) != Some(width)
        {
            self.invalidate_row_measurements();
        }
    }

    pub(crate) fn measurement_revision(&self) -> Option<MeasurementRevision> {
        let measurements = &self.row_measurements;
        measurements.sizes.as_ref()?;
        Some(MeasurementRevision {
            content: measurements.content_revision,
            width_typography: measurements.width_typography_revision,
        })
    }

    pub(crate) fn record_row_measurement(
        &mut self,
        key: &TableRowKey,
        height: f32,
        source: MeasurementSource,
    ) -> bool {
        if !height.is_finite() || height <= 0.0 {
            return false;
        }
        let Some(index) = self.order.index(key) else {
            return false;
        };
        let row = &self.order.rows[index];
        let old = self.row_measurements.get(row);
        let reported = matches!(source, MeasurementSource::Report);
        if !reported && old.is_some_and(|old| old.reported) {
            return false;
        }
        let old_height = old.map(|old| old.height);
        let height = if matches!(source, MeasurementSource::Cells { complete: false }) {
            height.max(old_height.unwrap_or(0.0))
        } else {
            height
        };
        let Some(sizes) = &mut self.row_measurements.sizes else {
            return false;
        };
        if old.is_some_and(|old| old.height == height && old.reported == reported) {
            return false;
        }
        sizes.insert(
            key.clone(),
            MeasuredRow {
                shape: row.into(),
                height,
                reported,
            },
        );
        if old_height.unwrap_or(self.row_height) == height
            || override_height(&self.row_sizes, key).is_some()
        {
            return false;
        }
        self.pending_row_sizes.insert(key.clone());
        self.geometry_changed(true);
        true
    }
}

pub(crate) fn override_height(sizes: &HashMap<RowKey, f32>, key: &TableRowKey) -> Option<f32> {
    match key {
        TableRowKey::Data(key) => sizes.get(key).copied(),
        TableRowKey::Group { .. } => None,
    }
}

pub(crate) fn row_size(
    row: &TableRow,
    default: f32,
    overrides: &HashMap<RowKey, f32>,
    measurements: &RowMeasurements,
) -> f64 {
    f64::from(
        override_height(overrides, &row.key)
            .or_else(|| measurements.get(row).map(|row| row.height))
            .unwrap_or(default),
    )
}

#[derive(Debug)]
pub(crate) struct RowReading {
    pub(crate) scroll: f64,
    anchor: ReadingAnchor<TableRowKey>,
    sticky_inset: f64,
    body_occluded: bool,
}

impl RowReading {
    pub(crate) fn capture(
        axis: &VirtualAxis,
        order: &RowOrder,
        scroll: f64,
        viewport: f64,
        sticky_inset: f64,
    ) -> Option<Self> {
        let edge = scroll + sticky_inset;
        let index = axis.lookup(edge).min(order.rows.len().checked_sub(1)?);
        let mut anchor = ReadingAnchor::capture(
            axis,
            scroll,
            viewport,
            ScrollAnchor::End,
            index,
            order.rows[index].key.clone(),
        );
        // The scrollable body starts below the sticky overlay, including during push-off.
        anchor.within_row_offset = (edge - axis.prefix(index)).max(0.0);
        Some(Self {
            scroll,
            anchor,
            sticky_inset,
            body_occluded: sticky_inset > 0.0 && sticky_inset >= viewport,
        })
    }

    pub(crate) fn matches_scroll(&self, offset: f64) -> bool {
        offset == self.scroll || offset == f64::from(self.scroll as f32)
    }

    pub(crate) fn restore(
        mut self,
        axis: &VirtualAxis,
        order: &RowOrder,
        previous: Option<&RowOrder>,
        viewport: f64,
        mode: ScrollAnchor,
        sticky: bool,
    ) -> f64 {
        self.anchor.at_tail &= mode == ScrollAnchor::End;
        if self.body_occluded && !self.anchor.at_tail {
            return self.scroll.min(axis.scroll_limit(viewport));
        }
        let index = order.index(&self.anchor.key).or_else(|| {
            let previous = previous?;
            (1..previous.rows.len()).find_map(|distance| {
                previous
                    .rows
                    .get(self.anchor.index.saturating_add(distance))
                    .and_then(|row| order.index(&row.key))
                    .or_else(|| {
                        let index = self.anchor.index.checked_sub(distance)?;
                        order.index(&previous.rows[index].key)
                    })
            })
        });
        if !sticky || self.anchor.at_tail || order.groups.is_empty() {
            return self.anchor.restore(axis, viewport, index);
        }
        let index = index.unwrap_or(self.anchor.index).min(order.rows.len() - 1);
        let leading = leading_group_height(axis, order, index).min(viewport);
        let edge = if matches!(&order.rows[index].key, TableRowKey::Group { .. }) {
            // At a group boundary a range of offsets exposes the same body edge.
            // Keep the visible part of the outgoing header through that interval.
            axis.prefix(index) - self.sticky_inset.min(leading)
        } else {
            self.anchor.restore(axis, 0.0, Some(index)) - leading
        };
        edge.clamp(0.0, axis.scroll_limit(viewport))
    }
}

pub(crate) fn leading_group_height(axis: &VirtualAxis, order: &RowOrder, index: usize) -> f64 {
    let preceding = order.groups.partition_point(|&group| group < index);
    preceding.checked_sub(1).map_or(0.0, |previous| {
        let group = order.groups[previous];
        axis.prefix(group + 1) - axis.prefix(group)
    })
}
