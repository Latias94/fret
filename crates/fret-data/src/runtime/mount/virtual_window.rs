//! Projects the admitted adapter coordinates onto retained layout nodes.

use std::collections::{BTreeMap, hash_map::Entry};

use fret_core::{
    ClipPath, Direction, NodeId, NodeStyle, OccupantId, UiTree,
    layout::{EdgeInsets, Length, OverflowAnchor, Position},
    runtime::AxisSizing,
};
use fret_loader::{Blake3Hasher, blake3_64};
use fret_render::Rect;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::{
    DataStore, UiValue, ValueKey,
    patch::{
        AdmittedWindow, VirtualAdapterError, VirtualAdapterSnapshot, VirtualAdapters,
        VirtualAdmission, VirtualAxis, VirtualAxisSize, VirtualItemKey, VirtualKeyLease,
        VirtualRegion, VirtualRevision, WindowBudget,
    },
};

use super::{BundleError, MountedBundle, Retained, build::VirtualWindow, rom, style, tree_error};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Occupant {
    pub(super) row: usize,
    pub(super) column: Option<usize>,
    pub(super) key: VirtualItemKey,
}

impl Occupant {
    pub(super) fn at(admitted: &AdmittedWindow, ordinal: usize) -> Option<Self> {
        let (row, column, key) = admitted.address(ordinal)?;
        Some(Self { row, column, key })
    }

    pub(super) fn index(&self) -> Result<UiValue, BundleError> {
        let index = |index| {
            i64::try_from(index)
                .map(UiValue::I64)
                .map_err(|_| rom::INVALID)
        };
        let row = index(self.row)?;
        Ok(if let Some(column) = self.column {
            UiValue::List([row, index(column)?].into())
        } else {
            row
        })
    }

    pub(super) fn project_value(
        &self,
        value: &UiValue,
        budget: WindowBudget,
    ) -> Result<UiValue, BundleError> {
        let VirtualItemKey::Cell { row, column } = &self.key else {
            return Ok(value.clone());
        };
        let column_index = self.column.ok_or(rom::INVALID)?;
        let region = VirtualRegion::for_axes(
            self.row < budget.frozen_rows,
            column_index < budget.frozen_columns,
        );
        let index = |index| {
            i64::try_from(index)
                .map(UiValue::I64)
                .map_err(|_| rom::INVALID)
        };
        Ok(UiValue::List(
            [
                index(column_index)?,
                UiValue::U64(public_key(column)?),
                region.name().into(),
                index(self.row)?,
                UiValue::U64(public_key(row)?),
                value.clone(),
            ]
            .into(),
        ))
    }
}

#[derive(Clone)]
pub(crate) struct EditPin {
    lease: VirtualKeyLease,
    address: Occupant,
    editor: OccupantId,
    value: UiValue,
}

impl EditPin {
    pub(super) fn active(&self, tree: &UiTree) -> bool {
        self.editor.is_live_in(tree)
            && (tree.text_commit_is_ime(self.editor.node)
                || tree
                    .focused_seats()
                    .any(|(_, node)| node == self.editor.node))
    }

    fn is_admitted(&self, admitted: &AdmittedWindow) -> bool {
        admitted
            .ordinal(self.address.row, self.address.column)
            .is_some()
    }
}

pub(crate) type EditPins = FxHashMap<u64, SmallVec<[EditPin; 1]>>;

impl MountedBundle {
    pub(super) fn edit_pins_expired(&self, tree: &UiTree) -> bool {
        self.virtual_windows
            .values()
            .flatten()
            .any(|window| window.edit_pins.iter().any(|pin| !pin.active(tree)))
    }

    pub(super) fn capture_edit_pins(
        &self,
        tree: &UiTree,
        id: &str,
        adapters: &VirtualAdapters,
        result: &mut EditPins,
    ) -> Result<(), BundleError> {
        if let Some(windows) = self.virtual_windows.get(id) {
            let Some((old, next)) = self.virtual_adapters.get(id).zip(adapters.get(id).cloned())
            else {
                return Ok(());
            };
            if old.generation() != next.generation() {
                return Ok(());
            }
            for window in windows {
                let previous = window
                    .edit_pins
                    .iter()
                    .filter(|pin| pin.active(tree))
                    .map(|pin| pin.editor.node);
                let mut pin_rows = SmallVec::<[&VirtualItemKey; 2]>::new();
                for editor in tree
                    .focused_seats()
                    .map(|(_, editor)| editor)
                    .chain(previous)
                    .chain(tree.active_ime_editors())
                {
                    let Some(index) = self.node_index(editor) else {
                        continue;
                    };
                    let Some(row) = window.rows.iter().find(|row| row.nodes.contains(&index))
                    else {
                        continue;
                    };
                    if pin_rows.contains(&&row.occupant.key) {
                        continue;
                    }
                    let Some(editor) = tree.occupant_id(editor) else {
                        continue;
                    };
                    let Some((row_index, column)) = adapters
                        .resolve_key_lease(id, &row.lease)
                        .map_err(BundleError::VirtualAdapter)?
                    else {
                        continue;
                    };
                    let value = next
                        .payload(row_index, column)
                        .or_else(|| old.payload(row.occupant.row, row.occupant.column))
                        .or_else(|| {
                            window
                                .edit_pins
                                .iter()
                                .find(|pin| pin.lease.key() == &row.occupant.key)
                                .map(|pin| &pin.value)
                        })
                        .ok_or(rom::INVALID)?
                        .clone();
                    let address = Occupant {
                        row: row_index,
                        column,
                        key: row.lease.key().clone(),
                    };
                    pin_rows.push(&row.occupant.key);
                    result.entry(window.identity).or_default().push(EditPin {
                        lease: row.lease.clone(),
                        address,
                        editor,
                        value,
                    });
                }
            }
        }
        Ok(())
    }
}

pub(super) fn admit_window<'a>(
    admission: &mut VirtualAdmission<'a>,
    adapter: &'a str,
    snapshot: &VirtualAdapterSnapshot,
    budget: WindowBudget,
    mut pins: SmallVec<[EditPin; 1]>,
) -> Result<AdmittedItems, BundleError> {
    let mut admit = |budget| {
        admission
            .admit(adapter, snapshot, budget)
            .map_err(BundleError::VirtualAdapter)
    };
    let mut admitted = admit(budget)?;
    let (mut occupants, skipped) = select_occupants(&admitted, budget, &pins)?;
    if skipped && budget.overscan != 0 {
        admitted = admit(WindowBudget {
            overscan: 0,
            ..budget
        })?;
        (occupants, _) = select_occupants(&admitted, budget, &pins)?;
    }
    pins.retain(|pin| !pin.is_admitted(&admitted) && occupants.contains(&pin.address));
    let grid_placements = snapshot
        .as_window()
        .map(|snapshot| snapshot.grid_placement(&admitted, budget))
        .transpose()
        .map_err(BundleError::VirtualAdapter)?
        .flatten()
        .map(|grid| {
            let columns = admitted.columns.as_ref().map_or(0, Vec::len);
            occupants
                .iter()
                .map(|occupant| {
                    let cell = admitted
                        .ordinal(occupant.row, occupant.column)
                        .filter(|_| columns != 0)
                        .map(|ordinal| grid.cell(ordinal / columns, ordinal % columns));
                    let rect = cell.map_or(Rect::new(-2.0, -2.0, 1.0, 1.0), |cell| cell.rect);
                    Placement {
                        origin: [rect.x, rect.y],
                        size: [Length::Px(rect.width), Length::Px(rect.height)].map(Some),
                        rtl: false,
                        bands: 0,
                        clip: cell
                            .and_then(|cell| cell.clip)
                            .and_then(rect_clip)
                            .or_else(|| rect_clip(Rect::new(-2.0, -2.0, 1.0, 1.0))),
                    }
                })
                .collect()
        });
    Ok(AdmittedItems {
        admitted,
        occupants,
        pins,
        grid_placements,
    })
}

pub(super) struct AdmittedItems {
    pub(super) admitted: std::sync::Arc<AdmittedWindow>,
    pub(super) occupants: Vec<Occupant>,
    pub(super) pins: SmallVec<[EditPin; 1]>,
    pub(super) grid_placements: Option<Vec<Placement>>,
}

fn select_occupants(
    admitted: &AdmittedWindow,
    budget: WindowBudget,
    pins: &[EditPin],
) -> Result<(Vec<Occupant>, bool), BundleError> {
    let mut occupants = (0..admitted.item_count())
        .map(|index| Occupant::at(admitted, index).ok_or(rom::INVALID))
        .collect::<Result<Vec<_>, _>>()?;
    let mut added_rows = SmallVec::<[usize; 2]>::new();
    let mut added_columns = SmallVec::<[usize; 2]>::new();
    let mut skipped = false;
    for pin in pins {
        if occupants
            .iter()
            .any(|occupant| occupant.key == *pin.lease.key())
        {
            continue;
        }
        let new_row = !added_rows.contains(&pin.address.row)
            && admitted
                .rows
                .binary_search_by_key(&pin.address.row, |(row, _)| *row)
                .is_err();
        let new_column = admitted
            .columns
            .as_ref()
            .zip(pin.address.column)
            .filter(|(columns, column)| {
                !added_columns.contains(column)
                    && columns
                        .binary_search_by_key(column, |(column, _)| *column)
                        .is_err()
            })
            .map(|(_, column)| column);
        let row_count = admitted.rows.len() + added_rows.len() + usize::from(new_row);
        let column_count = admitted.columns.as_ref().map_or(0, Vec::len)
            + added_columns.len()
            + usize::from(new_column.is_some());
        if occupants.len() == budget.cells
            || row_count > budget.rows
            || column_count > budget.columns.unwrap_or(0)
        {
            skipped = true;
            continue;
        }
        if new_row {
            added_rows.push(pin.address.row);
        }
        added_columns.extend(new_column);
        occupants.push(pin.address.clone());
    }
    occupants.sort_by_key(|occupant| (occupant.row, occupant.column));
    Ok((occupants, skipped))
}

pub(super) fn occupant_value<'a>(
    snapshot: &'a VirtualAdapterSnapshot,
    pins: &'a [EditPin],
    occupant: &Occupant,
) -> Result<&'a UiValue, BundleError> {
    snapshot
        .payload(occupant.row, occupant.column)
        .or_else(|| {
            pins.iter()
                .find(|pin| pin.address == *occupant)
                .map(|pin| &pin.value)
        })
        .ok_or(BundleError::VirtualAdapter(
            VirtualAdapterError::MissingItem,
        ))
}

fn public_key(key: &ValueKey) -> Result<u64, BundleError> {
    // ROM uses the engine's u64 RowKey domain. Reconciliation compares the original keys.
    let hash = |tag, bytes: &[u8]| {
        let mut hasher = Blake3Hasher::new();
        hasher.update(&[tag]);
        hasher.update(bytes);
        let [a, b, c, d, e, f, g, h, ..] = hasher.finalize();
        u64::from_le_bytes([a, b, c, d, e, f, g, h])
    };
    match key {
        ValueKey::U64(value) => Ok(*value),
        ValueKey::I64(value) => Ok(hash(0, &value.to_le_bytes())),
        ValueKey::Str(value) => Ok(hash(1, value.as_bytes())),
        _ => Err(rom::INVALID.into()),
    }
}

#[derive(Clone, PartialEq)]
struct Constraints {
    cross: f32,
    scale: [f32; 3],
    estimate: [Option<f32>; 2],
    locale: Option<u64>,
    catalog: super::dirty::LocaleKey,
    direction: Direction,
}

#[derive(Default)]
pub(super) struct WindowGeometry {
    revision: Option<VirtualRevision>,
    constraints: Option<Constraints>,
    measured: BTreeMap<usize, f32>,
    adjustments: Vec<(usize, f64)>,
    provider_measurements: bool,
    scroll_extent: [f32; 2],
    sample: Option<Sample>,
    anchor: Option<PendingAnchor>,
    reading: [Option<SavedReading>; 2],
    reading_scroll: Option<[f32; 2]>,
    measurement_scratch: Vec<(usize, f32)>,
}

#[derive(Clone, Copy, PartialEq)]
struct Sample {
    axes: [Option<VirtualAxis>; 2],
    size: [f32; 2],
    scroll: [f32; 2],
    layout: u64,
}

struct PendingAnchor {
    scroll: [f32; 2],
    target: [f32; 2],
    layout: u64,
}

#[derive(Clone, PartialEq)]
pub(super) struct Placement {
    origin: [f32; 2],
    size: [Option<Length>; 2],
    rtl: bool,
    bands: i32,
    clip: Option<ClipPath>,
}

impl Placement {
    pub(super) fn apply(&self, style: &mut NodeStyle) {
        style.position = Position::Absolute;
        style.margin = EdgeInsets::ZERO;
        style.inset = EdgeInsets {
            left: (!self.rtl).then_some(Length::Px(self.origin[0])),
            right: self.rtl.then_some(Length::Px(self.origin[0])),
            top: Length::Px(self.origin[1]),
            ..EdgeInsets::default()
        };
        for (size, (slot, preferred, min, max)) in self.size.into_iter().zip([
            (
                &mut style.w,
                &mut style.width,
                &mut style.min_width,
                &mut style.max_width,
            ),
            (
                &mut style.h,
                &mut style.height,
                &mut style.min_height,
                &mut style.max_height,
            ),
        ]) {
            if let Some(size) = size {
                *slot = Some(AxisSizing::Length(size));
                *preferred = size;
                *min = size;
                *max = size;
            }
        }
        style.z_index = self.bands;
        style.clip_path.clone_from(&self.clip);
    }
}

fn rect_clip(rect: Rect) -> Option<ClipPath> {
    let right = rect.x + rect.width;
    let bottom = rect.y + rect.height;
    ClipPath::polygon(&[
        [Length::Px(rect.x), Length::Px(rect.y)],
        [Length::Px(right), Length::Px(rect.y)],
        [Length::Px(right), Length::Px(bottom)],
        [Length::Px(rect.x), Length::Px(bottom)],
    ])
}

fn axis_count(snapshot: &VirtualAdapterSnapshot, axis: VirtualAxis) -> usize {
    match axis {
        VirtualAxis::Row => snapshot.row_count(),
        VirtualAxis::Column => snapshot
            .as_window()
            .and_then(|window| window.axis(axis))
            .map_or(0, |axis| axis.count),
    }
}

fn resolve_extent(
    bits: Option<u64>,
    environment: Option<crate::SurfaceEnvironment>,
    size: [f32; 2],
) -> Result<Option<f32>, BundleError> {
    let Some(bits) = bits else {
        return Ok(None);
    };
    let density = environment.map_or(1.0, |env| env.scale);
    let viewport = environment.map_or_else(
        || fret_core::layout::ViewportMetrics::new(size),
        |env| env.viewport,
    );
    let [width, height] = viewport.size;
    let extent = match super::pools::length(bits, density) {
        Some(Length::Px(px)) => px,
        Some(Length::Rem(rem)) => rem * viewport.root_font_size,
        Some(Length::Vw(value)) => width * value / 100.0,
        Some(Length::Vh(value)) => height * value / 100.0,
        Some(Length::Vmin(value)) => width.min(height) * value / 100.0,
        Some(Length::Vmax(value)) => width.max(height) * value / 100.0,
        _ => return Err(geometry_error()),
    };
    if extent == 0.0 && size == [0.0; 2] {
        return Ok(None);
    }
    if !extent.is_finite() || extent <= 0.0 {
        return Err(geometry_error());
    }
    Ok(Some(extent))
}

impl WindowGeometry {
    fn estimate(&self, axis: VirtualAxis) -> Option<f32> {
        self.constraints.as_ref()?.estimate[usize::from(axis == VirtualAxis::Column)]
    }

    fn offset(
        &self,
        snapshot: &VirtualAdapterSnapshot,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<f32, BundleError> {
        let provider = snapshot
            .axis_offset(axis, index, self.provider_measurements, self.estimate(axis))
            .ok_or_else(geometry_error)?;
        let mut start = f64::from(provider);
        if axis == VirtualAxis::Row {
            let count = self.adjustments.partition_point(|&(row, _)| row < index);
            if count != 0 {
                start += self.adjustments[count - 1].1;
            }
        }
        let start = start as f32;
        if start.is_finite() && start >= 0.0 {
            Ok(start)
        } else {
            Err(geometry_error())
        }
    }

    fn provider_size(
        &self,
        snapshot: &VirtualAdapterSnapshot,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<f32, BundleError> {
        snapshot
            .axis_size(axis, index, self.provider_measurements, self.estimate(axis))
            .ok_or_else(geometry_error)
    }

    fn rebuild_adjustments(
        &mut self,
        snapshot: &VirtualAdapterSnapshot,
    ) -> Result<(), BundleError> {
        let mut sum = 0.0;
        let mut adjustments = std::mem::take(&mut self.adjustments);
        adjustments.clear();
        for (&row, &size) in &self.measured {
            sum +=
                f64::from(size) - f64::from(self.provider_size(snapshot, VirtualAxis::Row, row)?);
            adjustments.push((row, sum));
        }
        self.adjustments = adjustments;
        Ok(())
    }

    fn size(
        &self,
        snapshot: &VirtualAdapterSnapshot,
        axis: VirtualAxis,
        index: usize,
    ) -> Result<f32, BundleError> {
        if axis == VirtualAxis::Row
            && let Some(&size) = self.measured.get(&index)
        {
            return Ok(size);
        }
        self.provider_size(snapshot, axis, index)
    }

    fn intrinsic(&self, snapshot: &VirtualAdapterSnapshot, row: usize) -> bool {
        snapshot
            .as_window()
            .and_then(|window| window.axis(VirtualAxis::Row))
            .is_some_and(|axis| {
                matches!(&axis.sizes, VirtualAxisSize::Estimated { measured, .. }
                if !self.provider_measurements || !measured.contains_key(&row))
            })
    }

    pub(super) fn restore_from(
        &mut self,
        prior: &VirtualWindow,
        old: &VirtualAdapterSnapshot,
        next: WindowTracks<'_>,
        view: ReadingView,
    ) -> Result<(), BundleError> {
        let geometry = &prior.geometry;
        if old.generation() != next.snapshot.generation()
            || geometry.sample.is_none() && geometry.anchor.is_none()
        {
            return Ok(());
        }
        self.constraints.clone_from(&geometry.constraints);
        let revision = super::adapter_revision(next.snapshot);
        self.revision = Some(revision);
        if super::adapter_revision(old) == revision {
            self.provider_measurements = geometry.provider_measurements;
            self.measured.clone_from(&geometry.measured);
            self.adjustments.clone_from(&geometry.adjustments);
        } else {
            self.provider_measurements = true;
        }
        let fallback;
        let reading = if geometry.reading_scroll == Some(view.scroll) {
            &geometry.reading
        } else {
            // Input can scroll between the last flush and adapter publication. In that
            // case use keys admitted under the previous revision, even if its oracle advanced.
            fallback = geometry.sample_reading(prior.tracks(old), view, false)?;
            &fallback
        };
        self.anchor = self.resolve_reading(next, view, reading)?;
        Ok(())
    }

    fn inline_sign(&self) -> f32 {
        if self
            .constraints
            .as_ref()
            .is_some_and(|constraints| constraints.direction.is_rtl())
        {
            -1.0
        } else {
            1.0
        }
    }

    fn sample_reading(
        &self,
        tracks: WindowTracks<'_>,
        view: ReadingView,
        lookup_unrealized: bool,
    ) -> Result<[Option<SavedReading>; 2], BundleError> {
        let scroll = self
            .anchor
            .as_ref()
            .filter(|anchor| anchor.scroll == view.scroll)
            .map_or(view.scroll, |anchor| anchor.target);
        let mut reading = [None, None];
        let signs = [self.inline_sign(), 1.0];
        for (component, axis) in view.axes.into_iter().enumerate() {
            let Some(axis) = axis else { continue };
            let scroll = scroll[component] * signs[component];
            if scroll <= 0.0 {
                continue;
            }
            let past_band = scroll + tracks.band_extent(self, axis)?;
            let count = axis_count(tracks.snapshot, axis);
            let mut first = 0;
            let mut end = count;
            while first < end {
                let mid = first + (end - first) / 2;
                if self.offset(tracks.snapshot, axis, mid + 1)? <= past_band {
                    first = mid + 1;
                } else {
                    end = mid;
                }
            }
            while first < count && tracks.is_in_band(axis, first) {
                first += 1;
            }
            if first == count {
                continue;
            }
            let after = (first + 1..count).find(|&index| !tracks.is_in_band(axis, index));
            let before = (0..first)
                .rev()
                .find(|&index| !tracks.is_in_band(axis, index));
            let mut keys = [None, None, None];
            for (slot, index) in [Some(first), after, before].into_iter().enumerate() {
                let Some(index) = index else { continue };
                keys[slot] = tracks.key(axis, index, lookup_unrealized)?;
            }
            reading[component] = Some(SavedReading {
                keys,
                within: (past_band - self.offset(tracks.snapshot, axis, first)?).max(0.0),
            });
        }
        Ok(reading)
    }

    fn resolve_reading(
        &self,
        tracks: WindowTracks<'_>,
        view: ReadingView,
        reading: &[Option<SavedReading>; 2],
    ) -> Result<Option<PendingAnchor>, BundleError> {
        let mut target = view.scroll;
        let signs = [self.inline_sign(), 1.0];
        for (component, axis) in view.axes.into_iter().enumerate() {
            let Some((axis, reading)) = axis.zip(reading[component].as_ref()) else {
                continue;
            };
            for (slot, key) in reading.keys.iter().enumerate() {
                let Some(key) = key else { continue };
                let found = if let Some(window) = tracks.snapshot.as_window() {
                    match window.index_of(axis, key) {
                        Ok(found) => found,
                        // The active revision can briefly lag a shared oracle during a host flush.
                        Err(VirtualAdapterError::StaleRevision) => tracks
                            .positions(axis)
                            .iter()
                            .find_map(|(index, candidate)| (candidate == key).then_some(*index)),
                        Err(error) => return Err(BundleError::VirtualAdapter(error)),
                    }
                } else {
                    tracks.snapshot.lookup(key)
                };
                if let Some(index) = found.filter(|&index| !tracks.is_in_band(axis, index)) {
                    let start = self.offset(tracks.snapshot, axis, index)?;
                    let within = if slot == 0 {
                        reading.within.min(self.size(tracks.snapshot, axis, index)?)
                    } else {
                        0.0
                    };
                    let band = tracks.band_extent(self, axis)?;
                    target[component] = (start + within - band).max(0.0) * signs[component];
                    break;
                }
            }
        }
        Ok((target != view.scroll).then_some(PendingAnchor {
            scroll: view.scroll,
            target,
            layout: view.layout,
        }))
    }
}

#[derive(Clone, Copy)]
pub(super) struct ReadingView {
    pub(super) scroll: [f32; 2],
    pub(super) axes: [Option<VirtualAxis>; 2],
    pub(super) layout: u64,
}

struct SavedReading {
    keys: [Option<ValueKey>; 3],
    within: f32,
}

#[derive(Clone, Copy)]
pub(super) struct WindowTracks<'a> {
    pub(super) snapshot: &'a VirtualAdapterSnapshot,
    pub(super) admitted: &'a AdmittedWindow,
    pub(super) budget: WindowBudget,
}

impl<'a> WindowTracks<'a> {
    fn positions(self, axis: VirtualAxis) -> &'a [(usize, ValueKey)] {
        match axis {
            VirtualAxis::Row => &self.admitted.rows,
            VirtualAxis::Column => self.admitted.columns.as_deref().unwrap_or_default(),
        }
    }

    fn is_in_band(self, axis: VirtualAxis, index: usize) -> bool {
        let frozen = match axis {
            VirtualAxis::Row => self.budget.frozen_rows,
            VirtualAxis::Column => self.budget.frozen_columns,
        };
        index < frozen
            || self
                .snapshot
                .as_window()
                .and_then(|window| window.axis(axis))
                .is_some_and(|axis| axis.sticky.binary_search(&index).is_ok())
    }

    fn band_extent(self, geometry: &WindowGeometry, axis: VirtualAxis) -> Result<f32, BundleError> {
        self.positions(axis)
            .iter()
            .filter(|(index, _)| self.is_in_band(axis, *index))
            .try_fold(0.0, |band, &(index, _)| {
                Ok(band + geometry.size(self.snapshot, axis, index)?)
            })
    }

    fn key(
        self,
        axis: VirtualAxis,
        index: usize,
        lookup_unrealized: bool,
    ) -> Result<Option<ValueKey>, BundleError> {
        let Some(window) = self.snapshot.as_window() else {
            return Ok(self.snapshot.key_at(index).cloned());
        };
        let positions = self.positions(axis);
        if let Ok(slot) = positions.binary_search_by_key(&index, |&(index, _)| index) {
            return Ok(Some(positions[slot].1.clone()));
        }
        if !lookup_unrealized {
            return Ok(None);
        }
        match window.key_at(axis, index) {
            Ok(key) => Ok(key),
            Err(VirtualAdapterError::StaleRevision) => Ok(None),
            Err(error) => Err(BundleError::VirtualAdapter(error)),
        }
    }
}

fn geometry_error() -> BundleError {
    BundleError::VirtualAdapter(VirtualAdapterError::InvalidGeometry)
}

impl VirtualWindow {
    fn tracks<'a>(&'a self, snapshot: &'a VirtualAdapterSnapshot) -> WindowTracks<'a> {
        WindowTracks {
            snapshot,
            admitted: &self.admitted,
            budget: self.budget,
        }
    }

    pub(super) fn scroll_axes(
        &self,
        nodes: &[Retained],
        tree: &UiTree,
    ) -> [Option<VirtualAxis>; 2] {
        let Some(parent) = self.parent.and_then(|index| nodes.get(index)) else {
            return [None; 2];
        };
        match tree.scroll_axes(parent.node) {
            [true, true] if self.budget.columns.is_some() => {
                [Some(VirtualAxis::Column), Some(VirtualAxis::Row)]
            }
            [true, false] => [Some(VirtualAxis::Row), None],
            [_, true] => [None, Some(VirtualAxis::Row)],
            _ => [None; 2],
        }
    }
}

impl MountedBundle {
    pub(super) fn refresh_virtual_geometry(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<bool, BundleError> {
        let mut released = false;
        for extent in self.virtual_scrolls.values_mut() {
            *extent = [0.0; 2];
        }
        for (adapter, windows) in &mut self.virtual_windows {
            let snapshot = self.virtual_adapters.get(adapter).ok_or(rom::INVALID)?;
            for window in windows {
                let axes = window.scroll_axes(&self.nodes, tree);
                let Some(parent) = window.parent.map(|parent| self.nodes[parent].node) else {
                    continue;
                };
                let scroll = tree.scroll_offset(parent);
                let size = tree
                    .scroll_viewport_rect(parent)
                    .or_else(|| tree.local_bounds(parent))
                    .map_or([0.0; 2], |rect| [rect.width, rect.height]);
                let mut sample = Sample {
                    axes,
                    size,
                    scroll,
                    layout: tree.surface_geometry_revision(parent),
                };
                let tracks = WindowTracks {
                    snapshot,
                    admitted: &window.admitted,
                    budget: window.budget,
                };
                let mut view = ReadingView {
                    scroll,
                    axes,
                    layout: sample.layout,
                };
                let geometry = &mut window.geometry;
                let environment = self.environment;
                let cross = if axes[0] == Some(VirtualAxis::Row) {
                    size[1]
                } else {
                    size[0]
                };
                let locale = tree
                    .root_locale()
                    .map(|locale| blake3_64(locale.as_bytes()));
                let [row, column] = window
                    .extents
                    .map(|bits| resolve_extent(bits, environment, size));
                let constraints = Constraints {
                    cross,
                    scale: environment.map_or([1.0, 1.0, 16.0], |env| {
                        [env.scale, env.font_scale, env.viewport.root_font_size]
                    }),
                    estimate: [row?, column?],
                    locale,
                    catalog: super::dirty::LocaleKey::sample(store),
                    direction: style::layout_direction(tree, parent),
                };
                let revision = super::adapter_revision(snapshot);
                if geometry.revision != Some(revision) {
                    geometry.revision = Some(revision);
                    geometry.provider_measurements = true;
                    geometry.measured.clear();
                    geometry.adjustments.clear();
                }
                let constraints_changed = geometry.constraints.as_ref() != Some(&constraints);
                if constraints_changed
                    && geometry
                        .constraints
                        .as_ref()
                        .is_some_and(|constraints| constraints.cross > 0.0)
                {
                    let next = WindowGeometry {
                        constraints: Some(constraints.clone()),
                        provider_measurements: false,
                        ..Default::default()
                    };
                    let reading = geometry.sample_reading(tracks, view, true)?;
                    geometry.anchor = next.resolve_reading(tracks, view, &reading)?;
                    geometry.provider_measurements = false;
                    geometry.measured.clear();
                    geometry.adjustments.clear();
                }
                geometry.constraints = Some(constraints);
                if let Some(pending) = &geometry.anchor
                    && pending.layout != sample.layout
                {
                    let limits = tree.scroll_limit(parent);
                    let clamped = std::array::from_fn(|i| {
                        pending.scroll[i].clamp(limits[i].min(0.0), limits[i].max(0.0))
                    });
                    if sample.scroll == clamped {
                        let _ = tree.compensate_prepend(
                            parent,
                            std::array::from_fn(|i| pending.target[i] - sample.scroll[i]),
                        );
                        sample.scroll = tree.scroll_offset(parent);
                        view.scroll = sample.scroll;
                    }
                    geometry.anchor = None;
                }
                if constraints_changed || geometry.sample != Some(sample) {
                    if geometry
                        .sample
                        .is_some_and(|prior| prior.layout != sample.layout)
                        && let Some(component) =
                            axes.iter().position(|axis| *axis == Some(VirtualAxis::Row))
                    {
                        let mut measured = std::mem::take(&mut geometry.measurement_scratch);
                        measured.clear();
                        for row in &window.rows {
                            if row.public_geometry && geometry.intrinsic(snapshot, row.occupant.row)
                            {
                                let size = self.nodes[row.nodes.clone()]
                                    .iter()
                                    .filter(|node| node.parent == window.parent && !node.secret)
                                    .filter_map(|node| tree.local_bounds(node.node))
                                    .map(|bounds| [bounds.width, bounds.height][component])
                                    .filter(|size| size.is_finite() && *size > 0.0)
                                    .fold(0.0, f32::max);
                                if size > 0.0 {
                                    if let Some((_, prior)) = measured
                                        .last_mut()
                                        .filter(|(index, _)| *index == row.occupant.row)
                                    {
                                        *prior = prior.max(size);
                                    } else {
                                        measured.push((row.occupant.row, size));
                                    }
                                }
                            }
                        }
                        if measured
                            .iter()
                            .any(|(row, size)| geometry.measured.get(row) != Some(size))
                        {
                            let reading = if geometry.anchor.is_none() {
                                Some(geometry.sample_reading(tracks, view, true)?)
                            } else {
                                None
                            };
                            geometry.measured.extend(measured.iter().copied());
                            while geometry.measured.len() > window.budget.rows {
                                geometry.measured.pop_first();
                            }
                            geometry.rebuild_adjustments(snapshot)?;
                            if let Some(reading) = reading {
                                geometry.anchor =
                                    geometry.resolve_reading(tracks, view, &reading)?;
                            }
                        }
                        geometry.measurement_scratch = measured;
                    }
                    geometry.reading = geometry.sample_reading(tracks, view, true)?;
                    geometry.reading_scroll = Some(view.scroll);
                    if axes != [None; 2]
                        && let Entry::Vacant(entry) = self.virtual_scrolls.entry(parent)
                    {
                        tree.node_mut(parent)
                            .map_err(tree_error)?
                            .edit_style(|style| style.overflow_anchor = OverflowAnchor::None)
                            .map_err(tree_error)?;
                        entry.insert([0.0; 2]);
                    }
                    window.geometry.scroll_extent = WindowProjection {
                        snapshot,
                        nodes: &self.nodes,
                        placements: &mut self.virtual_placements,
                        sample,
                        tree,
                    }
                    .project(window, |index| {
                        released = true;
                        if let Some(dirty) = &mut self.invalidation {
                            dirty.mark_node(index);
                        }
                    })?;
                    window.geometry.sample = Some(sample);
                }
                if let Some(extent) = self.virtual_scrolls.get_mut(&parent) {
                    for (total, size) in extent.iter_mut().zip(window.geometry.scroll_extent) {
                        *total = total.max(size);
                    }
                }
            }
        }
        for (&parent, &extent) in &self.virtual_scrolls {
            tree.node_mut(parent)
                .map_err(tree_error)?
                .set_scroll_content_extent(extent)
                .map_err(tree_error)?;
        }
        Ok(released)
    }
}

struct WindowProjection<'a> {
    snapshot: &'a VirtualAdapterSnapshot,
    nodes: &'a [Retained],
    placements: &'a mut FxHashMap<NodeId, Placement>,
    sample: Sample,
    tree: &'a mut UiTree,
}

impl WindowProjection<'_> {
    fn project(
        self,
        window: &mut VirtualWindow,
        mut release_size: impl FnMut(usize),
    ) -> Result<[f32; 2], BundleError> {
        let Self {
            snapshot,
            nodes,
            placements,
            sample,
            tree,
        } = self;
        let axes = sample.axes;
        let scrolls = axes != [None; 2];
        let positioned = window.grid_placements.as_deref().filter(|_| !scrolls);
        if !scrolls && positioned.is_none() {
            if !placements.is_empty() {
                for index in window.rows.iter().flat_map(|row| row.nodes.clone()) {
                    if nodes[index].parent == window.parent
                        && placements.remove(&nodes[index].node).is_some()
                    {
                        release_size(index);
                    }
                }
            }
            return Ok([0.0; 2]);
        }
        let mut bands = [0.0f32; 2];
        let geometry = &mut window.geometry;
        let tracks = WindowTracks {
            snapshot,
            admitted: &window.admitted,
            budget: window.budget,
        };
        let rtl = axes[0].is_some() && geometry.inline_sign() < 0.0;
        let scroll = [sample.scroll[0] * geometry.inline_sign(), sample.scroll[1]];
        let mut sticky = [SmallVec::<[(usize, f32); 8]>::new(), SmallVec::new()];
        for (component, axis) in axes
            .into_iter()
            .enumerate()
            .filter_map(|(component, axis)| Some((component, axis?)))
        {
            for &(index, _) in tracks.positions(axis) {
                if tracks.is_in_band(axis, index) {
                    sticky[component].push((index, bands[component] + scroll[component]));
                    bands[component] += geometry.size(snapshot, axis, index)?;
                }
            }
        }
        for (ordinal, row) in window.rows.iter().enumerate() {
            let mut placement = Placement {
                origin: [0.0; 2],
                size: [None; 2],
                rtl,
                bands: 0,
                clip: None,
            };
            if let Some(placements) = positioned {
                placement.clone_from(&placements[ordinal]);
            } else {
                let mut clip = [[0.0; 2]; 2];
                let mut clipped = false;
                for (component, axis) in axes.into_iter().enumerate() {
                    let Some(axis) = axis else {
                        placement.size[component] = Some(Length::Percent(100.0));
                        clip[component][1] = sample.size[component];
                        continue;
                    };
                    let index = match axis {
                        VirtualAxis::Row => row.occupant.row,
                        VirtualAxis::Column => row.occupant.column.ok_or(rom::INVALID)?,
                    };
                    let start = geometry.offset(snapshot, axis, index)?;
                    let size = geometry.size(snapshot, axis, index)?;
                    let band = sticky[component]
                        .binary_search_by_key(&index, |&(index, _)| index)
                        .ok()
                        .map(|slot| sticky[component][slot].1);
                    // A frozen band keeps its start edge in viewport coordinates.
                    placement.origin[component] = band.unwrap_or(start);
                    placement.bands += i32::from(band.is_some());
                    if !(axis == VirtualAxis::Row
                        && row.public_geometry
                        && geometry.intrinsic(snapshot, index))
                    {
                        placement.size[component] = Some(Length::Px(size));
                    }
                    let leading =
                        if band.is_none() && bands[component] > 0.0 && sample.size[component] > 0.0
                        {
                            (scroll[component] + bands[component] - start).clamp(0.0, size)
                        } else {
                            0.0
                        };
                    clipped |= leading > 0.0;
                    clip[component] = if component == 0 && rtl {
                        [0.0, size - leading]
                    } else {
                        [leading, size]
                    };
                }
                if clipped {
                    let [[left, right], [top, bottom]] = clip;
                    placement.clip = if left < right && top < bottom {
                        rect_clip(Rect::new(left, top, right - left, bottom - top))
                    } else {
                        rect_clip(Rect::new(-2.0, -2.0, 1.0, 1.0))
                    };
                }
            }
            let mut roots = row
                .nodes
                .clone()
                .filter(|&index| nodes[index].parent == window.parent);
            if let Some(index) = roots.next() {
                if roots.next().is_some() {
                    return Err(super::mount_error(
                        "E307",
                        "positioned virtual items require one retained root",
                    ));
                }
                let root = &nodes[index];
                let previous = placements.get(&root.node);
                if !tree.is_exiting_snapshot(root.node) && previous != Some(&placement) {
                    if previous.is_some_and(|prior| {
                        prior
                            .size
                            .into_iter()
                            .zip(placement.size)
                            .any(|(old, new)| old.is_some() && new.is_none())
                    }) {
                        release_size(index);
                    }
                    tree.node_mut(root.node)
                        .map_err(tree_error)?
                        .edit_style(|style| placement.apply(style))
                        .map_err(tree_error)?;
                    placements.insert(root.node, placement);
                }
            }
        }
        let [width, height] = axes.map(|axis| {
            axis.map_or(Ok(0.0), |axis| {
                geometry.offset(snapshot, axis, axis_count(snapshot, axis))
            })
        });
        Ok([width?, height?])
    }
}
