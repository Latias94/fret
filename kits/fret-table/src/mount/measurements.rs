use fret_base::NodeSlotToken;
use fret_core::UiTree;

use super::MountedTable;
use crate::{
    TableRowKey, TableWindow,
    row_geometry::{MeasurementRevision, MeasurementSource},
};

/// Identity and layout inputs captured for a deferred natural row-height report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowMeasurementToken {
    key: TableRowKey,
    revision: MeasurementRevision,
    slot: NodeSlotToken,
}

impl RowMeasurementToken {
    pub fn occupant_generation(&self) -> u64 {
        self.slot.generation()
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ResidentMeasurements {
    revision: MeasurementRevision,
    column_count: usize,
}

impl ResidentMeasurements {
    pub(super) fn for_window(window: &TableWindow) -> Option<Self> {
        Some(Self {
            revision: window.measurement_revision?,
            column_count: window.column_count(),
        })
    }
}

impl MountedTable {
    /// Captures the inputs of a resident row after reconciliation. A custom renderer
    /// can use the token to report a natural border-box height, including for group rows.
    pub fn row_measurement_token(&self, key: &TableRowKey) -> Option<RowMeasurementToken> {
        let revision = self.resident_measurements?.revision;
        (self.table.measurement_revision() == Some(revision)).then_some(())?;
        Some(RowMeasurementToken {
            key: key.clone(),
            revision,
            slot: self.row_slot_token(key)?,
        })
    }

    /// Queues a natural height for the next window. Returns whether the effective height
    /// changed. The report must still match the content, sizing inputs, and slot occupancy.
    /// A complete row report takes precedence over individual cell samples for those inputs.
    pub fn report_row_height(
        &mut self,
        tree: &UiTree,
        token: RowMeasurementToken,
        height: f32,
    ) -> bool {
        self.table.prepare_rows();
        if self.table.measurement_revision() != Some(token.revision)
            || self
                .resident_measurements
                .is_none_or(|context| context.revision != token.revision)
            || self
                .resolve_row_slot(tree, &token.key, token.slot)
                .is_none()
        {
            return false;
        }
        self.table
            .record_row_measurement(&token.key, height, MeasurementSource::Report)
    }

    /// Samples the natural height of the laid-out resident cells. A horizontal window
    /// contributes a lower bound until all columns are resident or a complete report arrives.
    /// Returns whether the host needs to plan another window (also sampled by `window`).
    pub fn measure_resident_rows(&mut self, tree: &UiTree) -> bool {
        let Some(context) = self.resident_measurements else {
            return false;
        };
        self.table.prepare_rows();
        if self.table.measurement_revision() != Some(context.revision)
            || !tree.has_settled_surface_layout(self.root)
        {
            return false;
        }
        let mut changed = false;
        for (key, node) in self.rows.slots() {
            let (TableRowKey::Data(row), Some(clips)) = (key, self.clips.get(&node)) else {
                continue;
            };
            if !self
                .rows
                .slot_token(key)
                .is_some_and(|token| self.resolve_row_slot(tree, key, token).is_some())
            {
                continue;
            }
            let mut measured_cells = 0;
            let height = clips
                .iter()
                .flatten()
                .flat_map(|&clip| tree.children(clip))
                .filter_map(|cell| {
                    let (key, occupant) = self.cell_targets.get(cell)?;
                    (key.row == *row && occupant.is_live_in(tree)).then_some(())?;
                    tree.local_bounds(*cell).map(|bounds| bounds.height)
                })
                .inspect(|_| measured_cells += 1)
                .reduce(f32::max);
            if let Some(height) = height {
                let chrome = tree.layout_box_model(node).map_or(0.0, |boxes| {
                    (boxes.border.height - boxes.content.height).max(0.0)
                });
                let height = if height + chrome > 0.0 {
                    height + chrome
                } else {
                    self.table.row_height()
                };
                changed |= self.table.record_row_measurement(
                    key,
                    height,
                    MeasurementSource::Cells {
                        complete: measured_cells == context.column_count,
                    },
                );
            }
        }
        changed
    }
}
