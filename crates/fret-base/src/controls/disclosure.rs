use fret_core::behaviors::PanelPresence;

use std::{collections::hash_map::Entry, time::Duration};

use fret_core::{
    ChangeReason, ChangeSource, CollectionTopology, EditPhase, FocusMode, ItemEligibility, NodeId,
    NodeStyle, OccupantEpoch, PseudoState as P, SeatId, SelectionCore, SelectionDelta, UiTree,
    behaviors::SelectionMode,
    input::ControlKeys,
    layout::Length,
    semantics::{Orientation, SemanticsActions as A, SemanticsRole as R},
};
use fret_data::{
    DataStore, SandboxTags, UiValue, WriterAuthority,
    schema::{PropSpec, PropType},
};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{BaseRuntime, RoutedInput, orientation, tabs::navigate_headers, within};
use crate::{
    ControlEvent, ControlId, ControlInput, ControlKind, ControlPartSpec, ControlPortSpec,
    ControlProjector, ControlSpec, ControlState, EditKey, EditOrigin, EditProposal, PartBinding,
    PartCardinality as Count, PartId, PortDelta, PortKind, RowKey,
    controls::Behavior,
    projector::{Projection, activation},
    registry::{CONTENT, TRIGGER, project, schema_parts, value_ports},
};

const OPEN: ControlPortSpec = ControlPortSpec {
    phase: fret_data::schema::PortPhase::Presence,
    name: "open",
    default_prop: Some("default-open"),
    request_action: Some("open_change"),
    kind: PortKind::Bool,
};
const VALUES: ControlPortSpec = ControlPortSpec::value(PortKind::Value);
const HEADING: PartId = PartId("heading");
const ATTRS: &[&str] = &["data-state", "data-orientation"];
const PARTS: [ControlPartSpec; 2] = [
    ControlPartSpec::new(TRIGGER.0, Count::One),
    ControlPartSpec::new(CONTENT.0, Count::One),
];
const REPEATED: [ControlPartSpec; 3] = [
    ControlPartSpec::new(TRIGGER.0, Count::OneOrMore),
    ControlPartSpec::new(CONTENT.0, Count::OneOrMore),
    ControlPartSpec::new(HEADING.0, Count::ZeroOrMore),
];
const AXIS: PropSpec = PropSpec::new("orientation", PropType::Enum(&["horizontal", "vertical"]));
const REVEAL: PropSpec = PropSpec::new("reveal-duration", PropType::Scalar);
const PROJECTIONS: [crate::ProjectionSpec; 3] = [
    project(None, R::Group, P::INVALID, ATTRS),
    project(Some(TRIGGER), R::Button, P::OPEN.union(P::INVALID), ATTRS),
    project(Some(CONTENT), R::Group, P::OPEN.union(P::INVALID), ATTRS),
];

pub(crate) const COLLAPSIBLE: ControlSpec = ControlSpec {
    tag: "collapsible",
    kind: ControlKind::Collapsible,
    sandbox_tag: SandboxTags::BOX,
    parts: &PARTS,
    schema_parts: &schema_parts(PARTS),
    ports: &value_ports(OPEN),
    properties: &[
        OPEN.value_properties()[0],
        OPEN.value_properties()[1],
        AXIS,
        REVEAL,
        PropSpec::new("atomic-change", PropType::Bool),
    ],
    projections: &PROJECTIONS,
    focus_owner: Some(TRIGGER),
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: ATTRS,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::RESETTABLE,
};
pub(crate) const ACCORDION: ControlSpec = ControlSpec {
    tag: "accordion",
    kind: ControlKind::Accordion,
    sandbox_tag: SandboxTags::BOX,
    parts: &REPEATED,
    schema_parts: &[
        REPEATED[0].to_part_spec().with_paired_key(CONTENT.0),
        REPEATED[1].to_part_spec().with_paired_key(TRIGGER.0),
        REPEATED[2].to_part_spec(),
    ],
    ports: &value_ports(VALUES),
    properties: &[
        VALUES.value_properties()[0],
        VALUES.value_properties()[1],
        AXIS,
        REVEAL,
        PropSpec::new("multiple", PropType::Bool),
        PropSpec::new("collapsible", PropType::Bool),
        PropSpec::new("heading-level", PropType::Scalar),
    ],
    projections: &[
        PROJECTIONS[0],
        PROJECTIONS[1],
        PROJECTIONS[2],
        project(Some(HEADING), R::Heading, P::empty(), &[]),
    ],
    keyed_parts: &[TRIGGER, CONTENT],
    metadata: crate::spec::TagMetadata::EMPTY,
    ..COLLAPSIBLE
};

#[derive(Debug)]
pub(crate) struct Disclosure {
    accordion: bool,
    multiple: bool,
    collapsible: bool,
    atomic_change: bool,
    heading_level: usize,
    orientation: Orientation,
    duration: Duration,
    parts_dirty: bool,
    pub(crate) keys: FxHashMap<NodeId, RowKey>,
    triggers: FxHashMap<RowKey, NodeId>,
    counterparts: FxHashMap<NodeId, NodeId>,
    duplicates: FxHashSet<NodeId>,
    selection: SelectionCore<RowKey>,
    selection_delta: SelectionDelta<RowKey>,
    last_accepted: Option<UiValue>,
    panels: FxHashMap<NodeId, Reveal>,
    moving: FxHashSet<NodeId>,
}

#[derive(Debug)]
struct Reveal {
    occupant: OccupantEpoch,
    progress: f32,
    start: (f32, f32),
    open: bool,
    open_from: Option<(Orientation, f32)>,
    frozen: Option<FrozenSize>,
}

#[derive(Debug)]
struct FrozenSize {
    axis: Orientation,
    size: Length,
    original: [Length; 4],
    grow: f32,
    slot: Option<fret_core::layout::AxisSizing>,
}

impl FrozenSize {
    fn slot(
        axis: Orientation,
        style: &mut NodeStyle,
    ) -> &mut Option<fret_core::layout::AxisSizing> {
        match axis {
            Orientation::Horizontal => &mut style.w,
            Orientation::Vertical => &mut style.h,
        }
    }

    fn fields(axis: Orientation, style: &mut NodeStyle) -> [&mut Length; 4] {
        if axis == Orientation::Vertical {
            [
                &mut style.height,
                &mut style.min_height,
                &mut style.max_height,
                &mut style.flex_basis,
            ]
        } else {
            [
                &mut style.width,
                &mut style.min_width,
                &mut style.max_width,
                &mut style.flex_basis,
            ]
        }
    }

    fn apply(&mut self, style: &mut NodeStyle, first: bool) {
        let imposed = fret_core::layout::AxisSizing::Fixed(self.size);
        let slot = Self::slot(self.axis, style);
        if first || *slot != Some(imposed) {
            self.slot = *slot;
            if slot.is_some() {
                *slot = Some(imposed);
            }
        }
        for (index, field) in Self::fields(self.axis, style).into_iter().enumerate() {
            let imposed = if index == 3 { Length::Auto } else { self.size };
            if first || *field != imposed {
                self.original[index] = *field;
                *field = imposed;
            }
        }
        if first || style.flex_grow != 0.0 {
            self.grow = std::mem::replace(&mut style.flex_grow, 0.0);
        }
    }

    fn restore(self, style: &mut NodeStyle) {
        let slot = Self::slot(self.axis, style);
        if *slot == Some(fret_core::layout::AxisSizing::Fixed(self.size)) {
            *slot = self.slot;
        }
        for (index, field) in Self::fields(self.axis, style).into_iter().enumerate() {
            let imposed = if index == 3 { Length::Auto } else { self.size };
            if *field == imposed {
                *field = self.original[index];
            }
        }
        if style.flex_grow == 0.0 {
            style.flex_grow = self.grow;
        }
    }
}

impl Reveal {
    fn new(occupant: OccupantEpoch, open: bool) -> Self {
        let progress = f32::from(open);
        Self {
            occupant,
            progress,
            start: (progress, progress),
            open,
            open_from: None,
            frozen: None,
        }
    }

    fn eased(&self) -> f32 {
        let end = f32::from(self.open);
        if !self.moving() {
            return end;
        }
        let (start, factor) = self.start;
        let remaining = (1.0 - (self.progress - start) / (end - start)).clamp(0.0, 1.0);
        end + (factor - end) * remaining.powi(3)
    }

    fn set_open(&mut self, tree: &UiTree, node: NodeId, axis: Orientation, open: bool) {
        if self.open != open {
            let from = (open && self.moving())
                .then(|| Self::visible_extent(tree, node, axis))
                .flatten();
            let factor = if from.is_some() {
                0.0
            } else {
                self.closing_factor()
            };
            self.start = (self.progress, factor);
            self.open_from = from.map(|extent| (axis, extent));
            self.open = open;
        }
    }

    fn moving(&self) -> bool {
        self.progress != f32::from(self.open)
    }

    fn visible_extent(tree: &UiTree, node: NodeId, axis: Orientation) -> Option<f32> {
        let bounds = tree.local_bounds(node)?;
        Some(if axis == Orientation::Vertical {
            bounds.height
        } else {
            bounds.width
        })
    }

    fn closing_factor(&self) -> f32 {
        if self.open_from.is_some() {
            1.0
        } else {
            self.eased()
        }
    }

    fn freeze(&mut self, tree: &mut UiTree, node: NodeId, axis: Orientation) {
        let Some(visible) = Self::visible_extent(tree, node, axis) else {
            return;
        };
        let factor = self.closing_factor();
        if visible <= 0.0 || factor <= 0.0 {
            return;
        }
        let mut frozen = FrozenSize {
            axis,
            size: Length::Px(visible / factor),
            original: [Length::Auto; 4],
            grow: 0.0,
            slot: None,
        };
        if let Ok(mut slot) = tree.node_mut(node) {
            let _ = slot.edit_style(|style| frozen.apply(style, true));
            self.frozen = Some(frozen);
        }
    }

    fn update(&mut self, tree: &mut UiTree, node: NodeId, axis: Orientation) {
        let moving = self.moving();
        let eased = self.eased();
        self.open_from = self
            .open_from
            .filter(|&(from_axis, _)| moving && from_axis == axis);
        let axis_index = usize::from(axis == Orientation::Vertical);
        tree.set_reveal_start_extent(node, axis_index, self.open_from.map(|(_, extent)| extent));
        tree.set_reveal_start_extent(node, 1 - axis_index, None);
        if let Some(owner) = tree
            .occupant_id(node)
            .filter(|owner| owner.epoch == self.occupant)
        {
            tree.set_panel_presence(
                owner,
                if self.open || moving {
                    PanelPresence::InFlowReveal
                } else {
                    PanelPresence::Park {
                        reserve_layout: false,
                    }
                },
            );
        }
        if let Ok(mut slot) = tree.node_mut(node) {
            if self
                .frozen
                .as_ref()
                .is_some_and(|freeze| self.open || !moving || freeze.axis != axis)
                && let Some(frozen) = self.frozen.take()
            {
                let _ = slot.edit_style(|style| frozen.restore(style));
            } else if let Some(frozen) = &mut self.frozen {
                let _ = slot.edit_style(|style| frozen.apply(style, false));
            }
            let factor = if moving {
                UiValue::F64(f64::from(eased.min(1.0 - f32::EPSILON)))
            } else {
                UiValue::Null
            };
            let (property, other) = if axis == Orientation::Vertical {
                ("reveal-height", "reveal-width")
            } else {
                ("reveal-width", "reveal-height")
            };
            let _ = slot.apply_property(other, &UiValue::Null);
            let _ = slot.apply_property(property, &factor);
        }
    }
}

impl Disclosure {
    pub(crate) fn new(kind: ControlKind) -> Self {
        Self {
            accordion: kind == ControlKind::Accordion,
            multiple: false,
            collapsible: true,
            atomic_change: false,
            heading_level: 3,
            orientation: Orientation::Vertical,
            duration: Duration::from_millis(160),
            parts_dirty: true,
            keys: FxHashMap::default(),
            triggers: FxHashMap::default(),
            counterparts: FxHashMap::default(),
            duplicates: FxHashSet::default(),
            selection: SelectionCore::new(SelectionMode::Single),
            selection_delta: SelectionDelta::default(),
            last_accepted: None,
            panels: FxHashMap::default(),
            moving: FxHashSet::default(),
        }
    }

    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.orientation = orientation(&prop("orientation"), Orientation::Vertical);
        let multiple = prop("multiple") == UiValue::Bool(true);
        if self.multiple != multiple {
            self.multiple = multiple;
            self.selection = SelectionCore::new(if multiple {
                SelectionMode::Multiple
            } else {
                SelectionMode::Single
            });
        }
        self.collapsible = prop("collapsible") != UiValue::Bool(false);
        self.atomic_change = prop("atomic-change").as_bool() == Some(true);
        let level = prop("heading-level");
        self.heading_level = level
            .as_f64()
            .or_else(|| level.as_i64().map(|level| level as f64))
            .filter(|level| (1.0..=6.0).contains(level) && level.fract() == 0.0)
            .map_or(3, |level| level as usize);
        self.duration = super::duration_prop(&prop("reveal-duration"), 160);
        self.parts_dirty = true;
    }

    pub(crate) fn default_value(&self) -> UiValue {
        if self.accordion {
            if self.multiple {
                UiValue::List(Default::default())
            } else {
                UiValue::Null
            }
        } else {
            UiValue::Bool(false)
        }
    }

    pub(crate) fn accepts(&self, value: &UiValue) -> bool {
        if !self.accordion {
            return matches!(value, UiValue::Bool(_));
        }
        if self.multiple {
            let mut seen = FxHashSet::default();
            value.as_list().is_some_and(|items| {
                items.iter().all(|item| {
                    RowKey::from_value(item)
                        .is_some_and(|key| self.triggers.contains_key(&key) && seen.insert(key))
                })
            })
        } else {
            self.has_key(value) || self.collapsible && *value == UiValue::Null
        }
    }

    fn has_key(&self, value: &UiValue) -> bool {
        RowKey::from_value(value).is_some_and(|key| self.triggers.contains_key(&key))
    }

    fn locked(&self, open: bool) -> bool {
        self.accordion && !self.multiple && !self.collapsible && open
    }

    fn normalize<'a>(
        &self,
        value: &UiValue,
        fallback: impl FnOnce() -> Option<&'a RowKey>,
    ) -> UiValue {
        if !self.accordion {
            return if self.accepts(value) {
                value.clone()
            } else {
                self.last_accepted.clone().unwrap_or(UiValue::Bool(false))
            };
        }
        let value = match value {
            UiValue::Str(_)
            | UiValue::I64(_)
            | UiValue::U64(_)
            | UiValue::Null
            | UiValue::List(_) => value,
            _ => self.last_accepted.as_ref().unwrap_or(&UiValue::Null),
        };
        if self.multiple {
            if self.accepts(value) {
                return value.clone();
            }
            let mut seen = FxHashSet::default();
            return Self::members(value)
                .iter()
                .filter(|item| {
                    RowKey::from_value(item)
                        .is_some_and(|key| self.triggers.contains_key(&key) && seen.insert(key))
                })
                .cloned()
                .collect::<Vec<_>>()
                .into();
        }
        let first = |value: &UiValue| {
            Self::members(value)
                .iter()
                .find(|item| self.has_key(item))
                .cloned()
        };
        first(value)
            .or_else(|| {
                if self.collapsible {
                    return None;
                }
                self.last_accepted
                    .as_ref()
                    .and_then(first)
                    .or_else(|| fallback().map(RowKey::to_value))
            })
            .unwrap_or_default()
    }

    fn members(value: &UiValue) -> &[UiValue] {
        value
            .as_list()
            .unwrap_or_else(|| std::slice::from_ref(value))
    }

    fn sync_selection(&mut self, value: &UiValue, parts: &[PartBinding]) {
        if !self.accordion || self.last_accepted.as_ref() == Some(value) {
            return;
        }
        let topology = SectionTopology {
            parts,
            keys: &self.keys,
            triggers: &self.triggers,
        };
        self.selection.clear(&mut self.selection_delta);
        for key in Self::members(value).iter().filter_map(RowKey::from_value) {
            self.selection
                .add(&key, &topology, &mut self.selection_delta);
        }
    }

    fn sync_parts(&mut self, tree: &mut UiTree, parts: &[crate::PartBinding]) {
        self.parts_dirty = false;
        self.triggers.clear();
        self.counterparts.clear();
        self.duplicates.clear();
        let mut content = FxHashSet::default();
        let mut panels = FxHashSet::default();
        let mut trigger = None;
        for part in parts.iter().filter(|part| part.owner.part == TRIGGER) {
            if !self.accordion {
                trigger = Some(part.node);
            } else if let Some(key) = self.keys.get(&part.node) {
                match self.triggers.entry(key.clone()) {
                    Entry::Vacant(entry) => {
                        entry.insert(part.node);
                    }
                    Entry::Occupied(_) => {
                        self.duplicates.insert(part.node);
                    }
                }
            }
        }
        for part in parts.iter().filter(|part| part.owner.part == CONTENT) {
            panels.insert(part.node);
            let trigger = if self.accordion {
                self.keys.get(&part.node).and_then(|key| {
                    if !content.insert(key) {
                        self.duplicates.insert(part.node);
                        return None;
                    }
                    self.triggers.get(key).copied()
                })
            } else {
                trigger
            };
            if let Some(trigger) = trigger {
                self.counterparts.insert(trigger, part.node);
                self.counterparts.insert(part.node, trigger);
            }
        }
        self.panels.retain(|node, reveal| {
            if panels.contains(node) {
                return true;
            }
            if tree.occupant_epoch(*node) == Some(reveal.occupant) {
                reveal.open = true;
                reveal.progress = 1.0;
                reveal.update(tree, *node, self.orientation);
            }
            false
        });
        self.moving.retain(|node| panels.contains(node));
    }

    fn key_matches(value: &UiValue, key: &RowKey) -> bool {
        match (value, key) {
            (UiValue::Str(value), RowKey::String(key)) => value.as_ref() == key.as_str(),
            (UiValue::I64(value), RowKey::Int(key)) => value == key,
            (UiValue::U64(value), RowKey::Uint(key)) => value == key,
            _ => false,
        }
    }

    fn open(&self, value: &UiValue, key: Option<&RowKey>) -> bool {
        if !self.accordion {
            return *value == UiValue::Bool(true);
        }
        key.is_some_and(|key| self.selection.contains(key))
    }

    fn proposal(&self, control: &ControlState, trigger: NodeId) -> Option<UiValue> {
        let value = control.controlled_value().accepted;
        if !self.accordion {
            return Some(UiValue::Bool(!self.open(value, None)));
        }
        let key = self.keys.get(&trigger)?;
        let open = self.selection.contains(key);
        if self.duplicates.contains(&trigger) || self.locked(open) {
            return None;
        }
        if self.multiple {
            let mut values = value.as_list().unwrap_or_default().to_vec();
            if open {
                values.retain(|item| !Self::key_matches(item, key));
            } else {
                values.push(key.to_value());
            }
            Some(UiValue::List(values.into()))
        } else if open {
            Some(UiValue::Null)
        } else {
            Some(key.to_value())
        }
    }

    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        projector.project(
            tree,
            control.spec,
            control.root,
            None,
            Projection {
                pseudo: control.projected_state(),
                ..Default::default()
            },
        );
        for binding in &control.parts {
            let node = binding.node;
            if binding.owner.part == HEADING {
                let mut projection = Projection::default();
                projection.semantics.level = Some(self.heading_level);
                projector.project(tree, control.spec, node, Some(HEADING), projection);
                continue;
            }
            let duplicate = self.duplicates.contains(&node);
            let open =
                !duplicate && self.open(control.controlled_value().accepted, self.keys.get(&node));
            let mut projection = Projection {
                pseudo: control.projected_state(),
                state: Some(if open { "open" } else { "closed" }),
                ..Default::default()
            };
            projection.pseudo.set(P::OPEN, open);
            projection
                .pseudo
                .set(P::INVALID, duplicate || control.issue().is_some());
            projection.semantics.orientation = Some(self.orientation);
            if binding.owner.part == TRIGGER {
                activation(
                    tree,
                    node,
                    FocusMode::All,
                    if self.accordion {
                        super::roving_keys(self.orientation)
                    } else {
                        ControlKeys::empty()
                    },
                );
                projection
                    .semantics
                    .controls
                    .extend(self.counterparts.get(&node).copied());
                projection.semantics.aria_disabled = duplicate || self.locked(open);
                projection.semantics.focus_when_disabled = self.locked(open)
                    && !tree.authored_semantics(node).is_some_and(|semantics| {
                        semantics
                            .flags
                            .contains(fret_core::semantics::SemanticsFlags::DISABLED)
                    });
                if control.writable() && !projection.semantics.aria_disabled {
                    projection.semantics.actions =
                        A::ACTIVATE | if open { A::COLLAPSE } else { A::EXPAND };
                }
            } else {
                projection.semantics.inert = !open;
                if self.accordion {
                    projection.semantics.labelled_by = self.counterparts.get(&node).copied();
                }
            }
            projector.project(
                tree,
                control.spec,
                node,
                Some(binding.owner.part),
                projection,
            );
        }
    }
}

struct SectionTopology<'a> {
    parts: &'a [PartBinding],
    keys: &'a FxHashMap<NodeId, RowKey>,
    triggers: &'a FxHashMap<RowKey, NodeId>,
}

impl CollectionTopology<RowKey> for SectionTopology<'_> {
    fn eligibility(&self, key: &RowKey) -> ItemEligibility {
        // External selections may expand disabled sections. Input separately checks the trigger.
        if self.triggers.contains_key(key) {
            ItemEligibility::EXISTS | ItemEligibility::VISIBLE | ItemEligibility::SELECTABLE
        } else {
            ItemEligibility::empty()
        }
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a RowKey>
    where
        RowKey: 'a,
    {
        self.parts.iter().filter_map(|part| {
            if part.owner.part != TRIGGER {
                return None;
            }
            let key = self.keys.get(&part.node)?;
            (self.triggers.get(key) == Some(&part.node)).then_some(key)
        })
    }
}

impl BaseRuntime {
    pub(super) fn sync_disclosure(&mut self, tree: &mut UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let Behavior::Disclosure(disclosure) = &mut control.behavior else {
            return;
        };
        if disclosure.parts_dirty {
            disclosure.sync_parts(tree, &control.parts);
        }
        let cancelled = disclosure.accordion
            && control
                .value_state
                .logical_draft()
                .is_some_and(|value| !disclosure.accepts(value));
        if cancelled {
            self.cancel(tree, id, true);
        }
        let control = &mut self.controls[id];
        let Behavior::Disclosure(disclosure) = &mut control.behavior else {
            return;
        };
        let canonical = if control.value_state.secret {
            UiValue::Null
        } else {
            disclosure.normalize(control.value_state.controlled_value().accepted, || {
                let topology = SectionTopology {
                    parts: &control.parts,
                    keys: &disclosure.keys,
                    triggers: &disclosure.triggers,
                };
                topology
                    .presentation_order()
                    .find(|&key| {
                        !tree
                            .pseudo_state(disclosure.triggers[key])
                            .contains(P::DISABLED)
                    })
                    .or_else(|| topology.presentation_order().next())
                    .and_then(|key| disclosure.triggers.get_key_value(key).map(|(key, _)| key))
            })
        };
        disclosure.sync_selection(&canonical, &control.parts);
        let accepted = &mut control.value_state.accepted;
        if *accepted != canonical {
            let raw = std::mem::replace(accepted, canonical.clone());
            if let Some(PortDelta::ValueChanged {
                control: changed,
                current,
                previous,
                ..
            }) = self.delta.ports.last_mut()
                && *changed == id
                && *current == raw
            {
                *current = canonical.clone();
                if *previous == *current {
                    self.delta.ports.pop();
                }
            } else if let Some(port) = control.spec.value_port() {
                self.delta.ports.push(PortDelta::ValueChanged {
                    control: id,
                    port: port.name,
                    previous: raw,
                    current: canonical.clone(),
                    revision: control.value_state.revision,
                    source: control.value_state.source,
                    reason: control.value_state.reason,
                });
            }
        }
        disclosure.last_accepted = (!control.value_state.secret).then_some(canonical);
        let mut recoveries = smallvec::SmallVec::<[_; 2]>::new();
        let mut updates = smallvec::SmallVec::<[_; 4]>::new();
        let immediate = disclosure.duration.is_zero() || tree.reduced_motion();
        for part in control
            .parts
            .iter()
            .filter(|part| part.owner.part == CONTENT)
        {
            let node = part.node;
            let Some(occupant) = tree.occupant_epoch(node) else {
                continue;
            };
            let key = disclosure.keys.get(&node);
            let open = !disclosure.duplicates.contains(&node)
                && disclosure.open(&control.value_state.accepted, key);
            let entry = disclosure.panels.entry(node);
            let added = match &entry {
                Entry::Vacant(_) => true,
                Entry::Occupied(entry) => entry.get().occupant != occupant,
            };
            let reveal = entry.or_insert_with(|| Reveal::new(occupant, open));
            if reveal.occupant != occupant {
                if let Some(frozen) = reveal.frozen.take()
                    && let Ok(mut slot) = tree.node_mut(node)
                {
                    let _ = slot.edit_style(|style| frozen.restore(style));
                }
                *reveal = Reveal::new(occupant, open);
            }
            let changed = reveal.open != open;
            if reveal.open && !open {
                if let Some(&trigger) = disclosure.counterparts.get(&node) {
                    recoveries.extend(
                        tree.focused_seats()
                            .filter(|(_, focused)| within(tree, *focused, node))
                            .map(|(seat, _)| (seat, trigger)),
                    );
                }
                if !immediate && reveal.frozen.is_none() {
                    reveal.freeze(tree, node, disclosure.orientation);
                }
            }
            reveal.set_open(tree, node, disclosure.orientation, open);
            if immediate {
                reveal.progress = f32::from(open);
            }
            if added || changed || reveal.frozen.is_some() || disclosure.moving.contains(&node) {
                updates.push(node);
            }
        }
        for (seat, trigger) in recoveries {
            let surface = super::presenting_root(tree, control.root);
            let _ = tree.set_focus_for_seat(surface, seat, trigger);
        }
        for node in updates {
            if let Some(reveal) = disclosure.panels.get_mut(&node) {
                reveal.update(tree, node, disclosure.orientation);
                if reveal.moving() {
                    disclosure.moving.insert(node);
                } else {
                    disclosure.moving.remove(&node);
                }
            }
        }
        if !disclosure.moving.is_empty() {
            if self.timed.insert(tree, id, control.root) {
                tree.request_anim_frame(control.root);
            } else {
                self.advance_disclosure(tree, id, Duration::MAX);
            }
        } else {
            self.timed.remove(&id);
        }
    }

    pub(super) fn advance_disclosure(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        elapsed: Duration,
    ) {
        let control = &mut self.controls[id];
        let Behavior::Disclosure(disclosure) = &mut control.behavior else {
            return;
        };
        let travel = if disclosure.duration.is_zero() || tree.reduced_motion() {
            1.0
        } else {
            (elapsed.as_secs_f32() / disclosure.duration.as_secs_f32()).clamp(0.0, 1.0)
        };
        let mut retired = false;
        disclosure.moving.retain(|node| {
            let Some(reveal) = disclosure.panels.get_mut(node) else {
                return false;
            };
            if tree.occupant_epoch(*node) != Some(reveal.occupant) {
                retired = true;
                return false;
            }
            reveal.progress = if reveal.open {
                (reveal.progress + travel).min(1.0)
            } else {
                (reveal.progress - travel).max(0.0)
            };
            reveal.update(tree, *node, disclosure.orientation);
            reveal.moving()
        });
        if retired {
            self.project(tree, id);
        } else if disclosure.moving.is_empty() {
            self.timed.remove(&id);
        } else {
            tree.request_anim_frame(control.root);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn activate_disclosure(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        if self.part_owner(target)?.part != TRIGGER {
            return None;
        }
        self.retire_stale_edit(tree, id);
        let control = &self.controls[id];
        let Behavior::Disclosure(disclosure) = &control.behavior else {
            return None;
        };
        let value = disclosure.proposal(control, target)?;
        if disclosure.atomic_change
            && let Some(occupant) = tree.occupant_id(control.root)
            && let authority @ (WriterAuthority::HostPath(path)
            | WriterAuthority::ProjectedHostPath { local: path, .. }) =
                self.resolve_writer_authority(tree, store, occupant)
        {
            return self.submit_queued_commit(
                tree,
                id,
                EditOrigin {
                    target,
                    surface,
                    seat,
                    source,
                },
                EditProposal::absolute(value, EditPhase::Commit, ChangeReason::TriggerToggle),
                authority,
                store.vector_projection(path),
            );
        }
        self.handle_with_reason(
            tree,
            store,
            surface,
            ControlInput {
                target,
                seat,
                source,
                event: ControlEvent::Commit(value),
            },
            fret_core::ChangeReason::TriggerToggle,
        )
    }

    pub(super) fn route_disclosure(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let Some(target) = input.tree.input_control_key() else {
            return false;
        };
        let Some(owner) = self
            .part_owner(target)
            .filter(|owner| owner.part == TRIGGER)
        else {
            return false;
        };
        let control = &self.controls[owner.control];
        let Behavior::Disclosure(disclosure) = &control.behavior else {
            return false;
        };
        let Some(key) = input.key() else {
            return false;
        };
        let seat = input.seat;
        let triggers = control
            .parts
            .iter()
            .filter(|part| {
                part.owner.part == TRIGGER && !disclosure.duplicates.contains(&part.node)
            })
            .map(|part| &part.node);
        navigate_headers(
            input.tree,
            input.surface,
            seat,
            triggers,
            target,
            &key,
            disclosure.orientation,
        )
        .is_some_and(|node| input.tree.set_focus_for_seat(input.surface, seat, node))
    }
}
