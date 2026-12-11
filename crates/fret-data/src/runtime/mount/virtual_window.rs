//! Projects the admitted adapter coordinates onto retained layout nodes.

use std::collections::BTreeMap;

use fret_core::{
    ClipPath, Direction, NodeId, NodeKind, NodeStyle, OccupantId, PointerFilter, UiTree,
    layout::{EdgeInsets, Length, OverflowAnchor, Position},
    runtime::AxisSizing,
};
use fret_loader::blake3_64;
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
    fn active(&self, tree: &UiTree) -> bool {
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
        adapters: &mut VirtualAdapters,
    ) -> Result<EditPins, BundleError> {
        let mut result = EditPins::default();
        for (id, windows) in &self.virtual_windows {
            let Some((old, next)) = self.virtual_adapters.get(id).zip(adapters.get(id).cloned())
            else {
                continue;
            };
            if old.generation() != next.generation() {
                continue;
            }
            for window in windows {
                let previous = window
                    .edit_pins
                    .iter()
                    .filter(|pin| pin.active(tree))
                    .map(|pin| pin.editor.node);
                let composing = window
                    .rows
                    .iter()
                    .flat_map(|row| &self.nodes[row.nodes.clone()])
                    .map(|node| node.node)
                    .filter(|&node| tree.text_commit_is_ime(node));
                let mut pin_rows = SmallVec::<[&VirtualItemKey; 2]>::new();
                for editor in tree
                    .focused_seats()
                    .map(|(_, editor)| editor)
                    .chain(previous)
                    .chain(composing)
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
                    let Some((row_index, column)) = next
                        .index_of_key(&row.occupant.key)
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
                    let Some(lease) = adapters
                        .lease_key(id, row.occupant.key.clone())
                        .map_err(BundleError::VirtualAdapter)?
                    else {
                        continue;
                    };
                    let Some((row_index, column)) = adapters
                        .resolve_key_lease(id, &lease)
                        .map_err(BundleError::VirtualAdapter)?
                    else {
                        continue;
                    };
                    let address = Occupant {
                        row: row_index,
                        column,
                        key: lease.key().clone(),
                    };
                    pin_rows.push(&row.occupant.key);
                    result.entry(window.identity).or_default().push(EditPin {
                        lease,
                        address,
                        editor,
                        value,
                    });
                }
            }
        }
        Ok(result)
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
    let occupants = match select_occupants(&admitted, budget, &pins) {
        Err(BundleError::VirtualAdapter(VirtualAdapterError::Capacity)) if budget.overscan != 0 => {
            admitted = admit(WindowBudget {
                overscan: 0,
                ..budget
            })?;
            select_occupants(&admitted, budget, &pins)?
        }
        selected => selected?,
    };
    pins.retain(|pin| !pin.is_admitted(&admitted));
    Ok(AdmittedItems {
        admitted,
        occupants,
        pins,
    })
}

pub(super) struct AdmittedItems {
    pub(super) admitted: std::sync::Arc<AdmittedWindow>,
    pub(super) occupants: Vec<Occupant>,
    pub(super) pins: SmallVec<[EditPin; 1]>,
}

fn select_occupants(
    admitted: &AdmittedWindow,
    budget: WindowBudget,
    pins: &[EditPin],
) -> Result<Vec<Occupant>, BundleError> {
    let mut occupants = (0..admitted.item_count())
        .map(|index| Occupant::at(admitted, index).ok_or(rom::INVALID))
        .collect::<Result<Vec<_>, _>>()?;
    let mut added_rows = SmallVec::<[usize; 2]>::new();
    let mut added_columns = SmallVec::<[usize; 2]>::new();
    for pin in pins {
        if occupants
            .iter()
            .any(|occupant| occupant.key == *pin.lease.key())
        {
            continue;
        }
        if !added_rows.contains(&pin.address.row)
            && admitted
                .rows
                .binary_search_by_key(&pin.address.row, |(row, _)| *row)
                .is_err()
        {
            added_rows.push(pin.address.row);
        }
        if let Some((columns, column)) = admitted.columns.as_ref().zip(pin.address.column)
            && !added_columns.contains(&column)
            && columns
                .binary_search_by_key(&column, |(column, _)| *column)
                .is_err()
        {
            added_columns.push(column);
        }
        let row_count = admitted.rows.len() + added_rows.len();
        let column_count = admitted.columns.as_ref().map_or(0, Vec::len) + added_columns.len();
        if occupants.len() == budget.cells
            || row_count > budget.rows
            || column_count > budget.columns.unwrap_or(0)
        {
            return Err(BundleError::VirtualAdapter(VirtualAdapterError::Capacity));
        }
        occupants.push(pin.address.clone());
    }
    occupants.sort_by_key(|occupant| (occupant.row, occupant.column));
    Ok(occupants)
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
    match key {
        ValueKey::U64(value) => Ok(*value),
        ValueKey::I64(value) => Ok(blake3_64(&value.to_le_bytes())),
        ValueKey::Str(value) => Ok(blake3_64(value.as_bytes())),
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
    tail: Option<(NodeId, [f32; 2])>,
    sample: Option<Sample>,
    anchor: Option<PendingAnchor>,
}

#[derive(Clone, Copy, PartialEq)]
struct Sample {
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
    bands: i32,
    clip: Option<ClipPath>,
}

impl Placement {
    pub(super) fn apply(&self, style: &mut NodeStyle) {
        style.position = Position::Absolute;
        style.margin = EdgeInsets::ZERO;
        style.inset = EdgeInsets {
            left: Some(Length::Px(self.origin[0])),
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

    pub(super) fn remove_tail(&mut self, tree: &mut UiTree) {
        if let Some((tail, _)) = self.tail.take() {
            let _ = tree.remove_subtree(tail);
        }
    }

    pub(super) fn keep_tail(&mut self, prior: &mut Self) {
        self.tail = prior.tail.take();
    }

    pub(super) fn restore_from(
        &mut self,
        prior: &Self,
        old: &VirtualAdapterSnapshot,
        next: &VirtualAdapterSnapshot,
        scroll: [f32; 2],
        axes: [Option<VirtualAxis>; 2],
        layout: u64,
    ) -> Result<(), BundleError> {
        if old.generation() != next.generation() || prior.sample.is_none() && prior.anchor.is_none()
        {
            return Ok(());
        }
        self.constraints.clone_from(&prior.constraints);
        self.revision = Some(super::adapter_revision(next));
        if super::adapter_revision(old) == super::adapter_revision(next) {
            self.provider_measurements = prior.provider_measurements;
            self.measured.clone_from(&prior.measured);
            self.adjustments.clone_from(&prior.adjustments);
        } else {
            self.provider_measurements = true;
        }
        self.anchor = prior.reading_anchor(old, next, self, scroll, axes, layout)?;
        Ok(())
    }

    fn reading_anchor(
        &self,
        old: &VirtualAdapterSnapshot,
        next: &VirtualAdapterSnapshot,
        next_geometry: &Self,
        scroll: [f32; 2],
        axes: [Option<VirtualAxis>; 2],
        layout: u64,
    ) -> Result<Option<PendingAnchor>, BundleError> {
        let reading = self
            .anchor
            .as_ref()
            .filter(|anchor| anchor.scroll == scroll)
            .map_or(scroll, |anchor| anchor.target);
        let mut target = reading;
        for (component, axis) in axes.into_iter().enumerate() {
            let Some(axis) = axis else { continue };
            if reading[component] <= 0.0 {
                continue;
            }
            let mut first = 0;
            let mut end = axis_count(old, axis);
            while first < end {
                let mid = first + (end - first) / 2;
                if self.offset(old, axis, mid + 1)? <= reading[component] {
                    first = mid + 1;
                } else {
                    end = mid;
                }
            }
            if first == axis_count(old, axis) {
                continue;
            }
            let neighbors = [Some(first), first.checked_add(1), first.checked_sub(1)]
                .into_iter()
                .flatten();
            for index in neighbors {
                let key = if let Some(window) = old.as_window() {
                    window
                        .key_at(axis, index)
                        .map_err(BundleError::VirtualAdapter)?
                } else {
                    old.key_at(index).cloned()
                };
                let Some(key) = key else {
                    continue;
                };
                let found = if let Some(window) = next.as_window() {
                    window
                        .index_of(axis, &key)
                        .map_err(BundleError::VirtualAdapter)?
                } else {
                    next.lookup(&key)
                };
                if let Some(found) = found {
                    let start = next_geometry.offset(next, axis, found)?;
                    let within = if index == first {
                        (reading[component] - self.offset(old, axis, first)?)
                            .clamp(0.0, next_geometry.size(next, axis, found)?)
                    } else {
                        0.0
                    };
                    target[component] = start + within;
                    break;
                }
            }
        }
        Ok((target != scroll).then_some(PendingAnchor {
            scroll,
            target,
            layout,
        }))
    }
}

fn geometry_error() -> BundleError {
    BundleError::VirtualAdapter(VirtualAdapterError::InvalidGeometry)
}

impl VirtualWindow {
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
    ) -> Result<(), BundleError> {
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
                    size,
                    scroll,
                    layout: tree.settled_layout_revision(),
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
                    geometry.anchor = geometry.reading_anchor(
                        snapshot,
                        snapshot,
                        &next,
                        scroll,
                        axes,
                        sample.layout,
                    )?;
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
                    }
                    geometry.anchor = None;
                }
                if !constraints_changed && geometry.sample == Some(sample) {
                    continue;
                }
                if !constraints_changed
                    && geometry
                        .sample
                        .is_some_and(|prior| prior.layout != sample.layout)
                    && let Some(component) =
                        axes.iter().position(|axis| *axis == Some(VirtualAxis::Row))
                {
                    let mut measured = BTreeMap::<usize, f32>::new();
                    for row in &window.rows {
                        if row.public_geometry && geometry.intrinsic(snapshot, row.occupant.row) {
                            for node in self.nodes[row.nodes.clone()]
                                .iter()
                                .filter(|node| node.parent == window.parent && !node.secret)
                            {
                                let size = tree
                                    .local_bounds(node.node)
                                    .map(|bounds| [bounds.width, bounds.height][component]);
                                if let Some(size) =
                                    size.filter(|size| size.is_finite() && *size > 0.0)
                                {
                                    let prior = measured.entry(row.occupant.row).or_default();
                                    *prior = prior.max(size);
                                }
                            }
                        }
                    }
                    if measured
                        .iter()
                        .any(|(row, size)| geometry.measured.get(row) != Some(size))
                    {
                        let mut next = WindowGeometry {
                            constraints: geometry.constraints.clone(),
                            provider_measurements: geometry.provider_measurements,
                            ..Default::default()
                        };
                        next.measured.clone_from(&geometry.measured);
                        next.measured.extend(measured);
                        while next.measured.len() > window.budget.rows {
                            next.measured.pop_first();
                        }
                        next.rebuild_adjustments(snapshot)?;
                        if geometry.anchor.is_none() {
                            geometry.anchor = geometry.reading_anchor(
                                snapshot,
                                snapshot,
                                &next,
                                sample.scroll,
                                axes,
                                sample.layout,
                            )?;
                        }
                        geometry.measured = next.measured;
                        geometry.adjustments = next.adjustments;
                    }
                }
                if axes != [None; 2] && self.virtual_scrolls.insert(parent) {
                    tree.node_mut(parent)
                        .map_err(tree_error)?
                        .edit_style(|style| style.overflow_anchor = OverflowAnchor::None)
                        .map_err(tree_error)?;
                }
                WindowProjection {
                    snapshot,
                    nodes: &self.nodes,
                    placements: &mut self.virtual_placements,
                    parent,
                    axes,
                    sample,
                    tree,
                }
                .project(window, |index| {
                    if let Some(dirty) = &mut self.invalidation {
                        dirty.mark_node(index);
                    }
                })?;
                window.geometry.sample = Some(sample);
            }
        }
        Ok(())
    }
}

struct WindowProjection<'a> {
    snapshot: &'a VirtualAdapterSnapshot,
    nodes: &'a [Retained],
    placements: &'a mut FxHashMap<NodeId, Placement>,
    parent: NodeId,
    axes: [Option<VirtualAxis>; 2],
    sample: Sample,
    tree: &'a mut UiTree,
}

impl WindowProjection<'_> {
    fn project(
        self,
        window: &mut VirtualWindow,
        mut release_size: impl FnMut(usize),
    ) -> Result<(), BundleError> {
        let Self {
            snapshot,
            nodes,
            placements,
            parent,
            axes,
            sample,
            tree,
        } = self;
        let scrolls = axes != [None; 2];
        let positioned = if scrolls {
            None
        } else {
            snapshot
                .as_window()
                .map(|snapshot| snapshot.grid_placement(&window.admitted, window.budget))
                .transpose()
                .map_err(BundleError::VirtualAdapter)?
                .flatten()
        };
        if !scrolls && positioned.is_none() {
            return Ok(());
        }
        let mut covered = [0.0f32; 2];
        let mut bands = [0.0f32; 2];
        let geometry = &mut window.geometry;
        let positions = |axis: VirtualAxis| match axis {
            VirtualAxis::Row => &window.admitted.rows[..],
            VirtualAxis::Column => window.admitted.columns.as_deref().unwrap_or_default(),
        };
        let mut sticky = [SmallVec::<[(usize, f32); 8]>::new(), SmallVec::new()];
        for (component, axis) in axes
            .into_iter()
            .enumerate()
            .filter_map(|(component, axis)| Some((component, axis?)))
        {
            let frozen = match axis {
                VirtualAxis::Row => window.budget.frozen_rows,
                VirtualAxis::Column => window.budget.frozen_columns,
            };
            let axis_snapshot = snapshot.as_window().and_then(|window| window.axis(axis));
            for &(index, _) in positions(axis) {
                if index < frozen
                    || axis_snapshot.is_some_and(|axis| axis.sticky.binary_search(&index).is_ok())
                {
                    sticky[component].push((index, bands[component] + sample.scroll[component]));
                    bands[component] += geometry.size(snapshot, axis, index)?;
                }
            }
        }
        for row in &window.rows {
            let mut placement = Placement {
                origin: [0.0; 2],
                size: [None; 2],
                bands: 0,
                clip: None,
            };
            if let Some(place) = &positioned {
                let cell = window
                    .admitted
                    .ordinal(row.occupant.row, row.occupant.column)
                    .zip(window.admitted.columns.as_ref().map(Vec::len))
                    .map(|(ordinal, columns)| place.cell(ordinal / columns, ordinal % columns));
                let rect = cell
                    .as_ref()
                    .map_or(Rect::new(-2.0, -2.0, 1.0, 1.0), |cell| cell.rect);
                placement.origin = [rect.x, rect.y];
                placement.size = [Length::Px(rect.width), Length::Px(rect.height)].map(Some);
                placement.clip = cell
                    .and_then(|cell| cell.clip)
                    .and_then(rect_clip)
                    .or_else(|| rect_clip(Rect::new(-2.0, -2.0, 1.0, 1.0)));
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
                    if band.is_none() || index == 0 && sample.scroll[component] == 0.0 {
                        covered[component] = covered[component].max(start + size);
                    }
                    let leading =
                        if band.is_none() && bands[component] > 0.0 && sample.size[component] > 0.0
                        {
                            (sample.scroll[component] + bands[component] - start).clamp(0.0, size)
                        } else {
                            0.0
                        };
                    clipped |= leading > 0.0;
                    clip[component] = [leading, size];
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
        if scrolls {
            let total = [0, 1].map(|i| {
                axes[i].map_or(Ok(0.0), |axis| {
                    geometry.offset(snapshot, axis, axis_count(snapshot, axis))
                })
            });
            let [width, height] = total;
            let size = [width?, height?];
            if size
                .into_iter()
                .zip(covered)
                .any(|(total, covered)| total > covered + 0.01)
            {
                let prior = geometry.tail.filter(|&(id, _)| tree.kind(id).is_some());
                let tail = match prior {
                    Some((tail, _)) => tail,
                    None => {
                        let mut style = NodeStyle::default();
                        style.pointer_filter = PointerFilter::IgnoreSelf;
                        tree.spawn_child(parent, NodeKind::Box, style)
                            .map_err(tree_error)?
                    }
                };
                if prior == Some((tail, size)) {
                    return Ok(());
                }
                geometry.tail = Some((tail, size));
                let marker = Placement {
                    origin: size.map(|size| (size - 1.0).max(0.0)),
                    size: axes.map(|axis| Some(Length::Px(if axis.is_some() { 1.0 } else { 0.5 }))),
                    bands: 0,
                    clip: None,
                };
                tree.node_mut(tail)
                    .map_err(tree_error)?
                    .edit_style(|style| marker.apply(style))
                    .map_err(tree_error)?;
            } else {
                geometry.remove_tail(tree);
            }
        }
        Ok(())
    }
}
