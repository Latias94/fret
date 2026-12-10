use std::{cmp::Ordering, time::Duration};

use fret_core::{
    ChangeReason, ChangeSource, CursorIcon, EditPhase, FocusMode, InputEvent, KeyCode,
    NavDirection, NodeId, OccupantId, PointerButton, PointerFilter, PointerId, PseudoState as P,
    ScrollWriteLease, SeatId, TransactionId, UiTree,
    behaviors::Interaction,
    input::{
        ArenaCandidateId, CandidateState, ControlKeys, DragAxis, GestureCollector,
        GestureRegistration, GestureSpec, OwnerStamp, PointerLockCursor, SequencePhase,
    },
    layout::{AxisSizing, ContainerTopology, FlexDirection, Length, Position},
    semantics::{
        Orientation, SemanticActionRequest, SemanticsActions as A, SemanticsNumeric,
        SemanticsRole as Role,
    },
};
use fret_data::{
    DataStore, SandboxTags, UiValue,
    frame::SettlementOutcome,
    schema::{PropSpec, PropType},
};
use fret_render::Rect;
use smallvec::SmallVec;

use super::{
    BaseRuntime, ControlEvent, ControlInput, ControlState, PointerContact, RoutedInput,
    authored_order,
};
use crate::{
    ControlId, ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlSpec,
    EditKey, EditOrigin, EditProposal, PartCardinality as Count, PartId, PartPlacement, PortKind,
    controls::{
        Behavior,
        drag_number::scalar,
        pointer_lease::{PointerLease, PointerRoute},
    },
    logical_axis::{
        axis_step, drag_sign, horizontal_reversed, inline_step, is_rtl, track_reversed,
    },
    projector::Projection,
    registry::{HANDLE, project, schema_parts, value_ports},
};

const TRACK: PartId = PartId("track");
const THUMB: PartId = PartId("thumb");
const FILL: PartId = PartId("fill");
const FIRST: PartId = PartId("first");
const SECOND: PartId = PartId("second");
const VIEWPORT: PartId = PartId("viewport");
const AREA_TRACKS: [PartId; 2] = [PartId("horizontal_track"), PartId("vertical_track")];
const AREA_THUMBS: [PartId; 2] = [PartId("horizontal_thumb"), PartId("vertical_thumb")];
const AXES: [Orientation; 2] = [Orientation::Horizontal, Orientation::Vertical];

const ORIENTATION: PropSpec =
    PropSpec::new("orientation", PropType::Enum(&["horizontal", "vertical"]));
const STEP: PropSpec = PropSpec::new("step", PropType::Scalar);
const MIN_THUMB: PropSpec = PropSpec::new("min-thumb-length", PropType::Scalar);
const SCROLL_IDLE: Duration = Duration::from_millis(600);
const SCROLL_FADE: Duration = Duration::from_millis(200);
const SCROLL_HIDDEN: Duration = Duration::from_millis(800);
const EXACT_F64_INTEGER: f64 = (1_u64 << 53) as f64;
const MAX_EXACT_DECIMAL_POWER: u32 = 22;
const ATTRS: &[&str] = &[
    "data-orientation",
    "data-invalid",
    "data-disabled",
    "data-active",
];
const SCROLL_ATTRS: &[&str] = &[
    "data-orientation",
    "data-invalid",
    "data-disabled",
    "data-active",
    "data-overflow-start",
    "data-overflow-end",
];
const NUMERIC_ACTIONS: A = A::SET_VALUE.union(A::INCREMENT).union(A::DECREMENT);

const fn direct(part: PartId, count: Count) -> ControlPartSpec {
    ControlPartSpec {
        placement: PartPlacement::DirectChild,
        ..ControlPartSpec::new(part.0, count)
    }
}

const fn overlay_thumb(part: PartId, track: PartId) -> ControlPartSpec {
    ControlPartSpec {
        placement: PartPlacement::DirectChildOrChildOf(track.0),
        ..ControlPartSpec::new(part.0, Count::ZeroOrOne)
    }
}

const SLIDER_VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Value);
const SLIDER_PARTS: [ControlPartSpec; 3] = [
    ControlPartSpec::new(TRACK.0, Count::One),
    ControlPartSpec::new(THUMB.0, Count::OneOrMore),
    ControlPartSpec::new(FILL.0, Count::ZeroOrOne),
];
pub(crate) const SLIDER: ControlSpec = ControlSpec {
    tag: "slider",
    kind: ControlKind::Slider,
    sandbox_tag: SandboxTags::BOX,
    parts: &SLIDER_PARTS,
    ports: &value_ports(SLIDER_VALUE),
    focus_owner: Some(THUMB),
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: ATTRS,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::RESETTABLE,
    schema_parts: &schema_parts(SLIDER_PARTS),
    properties: &[
        SLIDER_VALUE.value_properties()[0],
        SLIDER_VALUE.value_properties()[1],
        PropSpec::new("min", PropType::Scalar),
        PropSpec::new("max", PropType::Scalar),
        PropSpec::new("minimum", PropType::Scalar),
        PropSpec::new("maximum", PropType::Scalar),
        STEP,
        PropSpec::new("large-step", PropType::Scalar),
        ORIENTATION,
        PropSpec::new("collision", PropType::Enum(&["none", "push", "swap"])),
        PropSpec::new("min-steps-between-values", PropType::Scalar),
    ],
    projections: &[
        project(None, Role::Box, P::INVALID, ATTRS),
        project(Some(TRACK), Role::Box, P::INVALID, ATTRS),
        project(Some(THUMB), Role::Slider, P::INVALID, ATTRS),
        project(Some(FILL), Role::Box, P::INVALID, ATTRS),
    ],
};

const NUMBER_VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Number);
const SPLIT_PARTS: [ControlPartSpec; 3] = [
    direct(FIRST, Count::One),
    direct(HANDLE, Count::One),
    direct(SECOND, Count::One),
];
pub(crate) const SPLIT_PANE: ControlSpec = ControlSpec {
    tag: "split_pane",
    kind: ControlKind::SplitPane,
    sandbox_tag: SandboxTags::BOX,
    parts: &SPLIT_PARTS,
    ports: &value_ports(NUMBER_VALUE),
    focus_owner: Some(HANDLE),
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: ATTRS,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::EMPTY,
    schema_parts: &schema_parts(SPLIT_PARTS),
    properties: &[
        NUMBER_VALUE.value_properties()[0],
        NUMBER_VALUE.value_properties()[1],
        ORIENTATION,
        STEP,
        PropSpec::new("min-first", PropType::Scalar),
        PropSpec::new("min-second", PropType::Scalar),
        PropSpec::new("max-first", PropType::Scalar),
        PropSpec::new("max-second", PropType::Scalar),
        PropSpec::new("reset-ratio", PropType::Scalar),
    ],
    projections: &[
        project(None, Role::Box, P::INVALID, ATTRS),
        project(Some(HANDLE), Role::Splitter, P::INVALID, ATTRS),
    ],
};

const SCROLL_VISIBILITY: PropSpec = PropSpec::new(
    "visibility",
    PropType::Enum(&["always", "hover", "scrolling"]),
);
const SCROLL_PARTS: [ControlPartSpec; 3] = [
    ControlPartSpec::new(TRACK.0, Count::One),
    ControlPartSpec::new(THUMB.0, Count::One),
    direct(VIEWPORT, Count::ZeroOrOne),
];
pub(crate) const SCROLL_BAR: ControlSpec = ControlSpec {
    tag: "scroll_bar",
    kind: ControlKind::ScrollBar,
    sandbox_tag: SandboxTags::BOX,
    parts: &SCROLL_PARTS,
    ports: &value_ports(NUMBER_VALUE),
    focus_owner: Some(THUMB),
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: SCROLL_ATTRS,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::EMPTY,
    schema_parts: &schema_parts(SCROLL_PARTS),
    properties: &[
        NUMBER_VALUE.value_properties()[0],
        NUMBER_VALUE.value_properties()[1],
        ORIENTATION,
        STEP,
        MIN_THUMB,
        SCROLL_VISIBILITY,
        PropSpec::new("content-size", PropType::Scalar),
        PropSpec::new("viewport-size", PropType::Scalar),
    ],
    projections: &[
        project(None, Role::Box, P::INVALID, SCROLL_ATTRS),
        project(Some(TRACK), Role::Box, P::INVALID, SCROLL_ATTRS),
        project(Some(THUMB), Role::ScrollBar, P::INVALID, SCROLL_ATTRS),
        project(Some(VIEWPORT), Role::ScrollView, P::INVALID, SCROLL_ATTRS),
    ],
};

const AREA_PARTS: [ControlPartSpec; 5] = [
    direct(VIEWPORT, Count::One),
    direct(AREA_TRACKS[0], Count::ZeroOrOne),
    overlay_thumb(AREA_THUMBS[0], AREA_TRACKS[0]),
    direct(AREA_TRACKS[1], Count::ZeroOrOne),
    overlay_thumb(AREA_THUMBS[1], AREA_TRACKS[1]),
];
pub(crate) const SCROLL_AREA: ControlSpec = ControlSpec {
    tag: "scroll_area",
    kind: ControlKind::ScrollArea,
    sandbox_tag: SandboxTags::BOX,
    parts: &AREA_PARTS,
    ports: &[],
    focus_owner: Some(VIEWPORT),
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: SCROLL_ATTRS,
    parked_input_keepalive: false,
    metadata: crate::spec::TagMetadata::EMPTY,
    schema_parts: &schema_parts(AREA_PARTS),
    properties: &[STEP, MIN_THUMB, SCROLL_VISIBILITY],
    projections: &[
        project(None, Role::Box, P::INVALID, SCROLL_ATTRS),
        project(Some(VIEWPORT), Role::ScrollView, P::INVALID, SCROLL_ATTRS),
        project(Some(AREA_TRACKS[0]), Role::Box, P::INVALID, SCROLL_ATTRS),
        project(
            Some(AREA_THUMBS[0]),
            Role::ScrollBar,
            P::INVALID,
            SCROLL_ATTRS,
        ),
        project(Some(AREA_TRACKS[1]), Role::Box, P::INVALID, SCROLL_ATTRS),
        project(
            Some(AREA_THUMBS[1]),
            Role::ScrollBar,
            P::INVALID,
            SCROLL_ATTRS,
        ),
    ],
};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Domain {
    min: f64,
    max: f64,
    step: f64,
}

impl Domain {
    fn numeric(self, value: f64) -> SemanticsNumeric {
        SemanticsNumeric {
            value: value.clamp(self.min, self.max),
            min: self.min,
            max: self.max,
            step: self.step,
        }
    }

    fn at(self, fraction: f64) -> f64 {
        self.min + (self.max - self.min) * fraction.clamp(0.0, 1.0)
    }

    fn fraction(self, value: f64) -> f64 {
        if self.min < self.max {
            ((value - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn snap(self, value: f64, decimal_scale: Option<f64>) -> f64 {
        if value <= self.min || value >= self.max {
            return value.clamp(self.min, self.max);
        }
        let snapped = decimal_scale
            .and_then(|scale| {
                let min = (self.min * scale).round();
                let step = (self.step * scale).round();
                let ticks = ((value * scale - min) / step).round();
                let point = ticks.mul_add(step, min);
                (ticks <= EXACT_F64_INTEGER && point.abs() <= EXACT_F64_INTEGER)
                    .then(|| point / scale)
            })
            .unwrap_or_else(|| self.min + ((value - self.min) / self.step).round() * self.step);
        if snapped.is_finite() {
            snapped.clamp(self.min, self.max)
        } else {
            value
        }
    }

    fn decimal_scale(self) -> Option<f64> {
        let mut scale = 1.0;
        for _ in 0..=MAX_EXACT_DECIMAL_POWER {
            let min = (self.min * scale).round();
            let step = (self.step * scale).round();
            if min.abs() > EXACT_F64_INTEGER || step > EXACT_F64_INTEGER {
                break;
            }
            if step > 0.0 && min / scale == self.min && step / scale == self.step {
                return Some(scale);
            }
            scale *= 10.0;
        }
        None
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Collision {
    #[default]
    None,
    Push,
    Swap,
}

#[derive(Clone, Copy)]
enum SliderEdit {
    Discrete(f64),
    Pointer { value: f64, previous: Option<f64> },
    Revalidate,
}

type Values = SmallVec<[f64; 4]>;

#[derive(Debug)]
struct Slider {
    domain: Domain,
    decimal_scale: Option<f64>,
    collision: Collision,
    gap_steps: f64,
    large_step: f64,
    thumbs: SmallVec<[NodeId; 4]>,
    pending_focus: Option<SwapFocus>,
}

#[derive(Debug)]
struct SwapFocus {
    key: EditKey,
    surface: NodeId,
    original: OccupantId,
    focus_revision: u64,
    proposed: NodeId,
    proposal: UiValue,
}

impl Slider {
    fn canonical_thumb(&self, focus: &SwapFocus, accepted: &UiValue) -> Option<NodeId> {
        let proposed = self
            .thumbs
            .iter()
            .position(|&thumb| thumb == focus.proposed)?;
        let canonical = self.values(accepted);
        let mut peers = self.values(&focus.proposal);
        peers.remove(proposed);
        let distance = |skip| {
            canonical
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != skip)
                .zip(&peers)
                .map(|((_, actual), expected)| (actual - expected).abs())
                .sum::<f64>()
        };
        let index = (0..canonical.len()).min_by(|&left, &right| {
            distance(left)
                .total_cmp(&distance(right))
                .then_with(|| left.abs_diff(proposed).cmp(&right.abs_diff(proposed)))
        })?;
        self.thumbs.get(index).copied()
    }

    fn gap(&self) -> f64 {
        let slots = self.thumbs.len().saturating_sub(1);
        if slots == 0 {
            return 0.0;
        }
        (self.domain.step * self.gap_steps).min((self.domain.max - self.domain.min) / slots as f64)
    }

    fn values(&self, value: &UiValue) -> Values {
        let count = self.thumbs.len().max(1);
        let mut values = Values::new();
        if let Some(list) = value.as_list() {
            values.extend(list.iter().take(count).filter_map(scalar));
        } else if let Some(value) = scalar(value) {
            values.push(value);
        }
        if values.len() != count {
            values.clear();
            let span = count.saturating_sub(1).max(1) as f64;
            values.extend((0..count).map(|index| self.domain.at(index as f64 / span)));
        }
        values.sort_unstable_by(f64::total_cmp);
        let gap = self.gap();
        let mut lower = self.domain.min;
        for (index, value) in values.iter_mut().enumerate() {
            let upper = (self.domain.max - (count - 1 - index) as f64 * gap).max(lower);
            *value = value.clamp(lower, upper).min(self.domain.max);
            lower = (*value + gap).min(self.domain.max);
        }
        values
    }

    fn numeric(&self, values: &[f64], index: usize) -> SemanticsNumeric {
        let mut domain = self.domain;
        match self.collision {
            Collision::None => domain = self.neighbor_domain(values, index),
            Collision::Push => {
                let gap = self.gap();
                domain.min = (domain.min + index as f64 * gap).min(values[index]);
                domain.max =
                    (domain.max - (values.len() - 1 - index) as f64 * gap).max(values[index]);
            }
            Collision::Swap => {}
        }
        domain.numeric(values[index])
    }

    fn neighbor_domain(&self, values: &[f64], index: usize) -> Domain {
        let mut domain = self.domain;
        let gap = self.gap();
        if let Some(previous) = index.checked_sub(1) {
            domain.min = (values[previous] + gap).min(values[index]);
        }
        if let Some(next) = values.get(index + 1) {
            domain.max = (*next - gap).max(values[index]);
        }
        domain
    }

    fn encode(&self, values: Values, previous: &UiValue) -> UiValue {
        if values.len() == 1 && previous.as_list().is_none() {
            UiValue::F64(values[0])
        } else {
            UiValue::List(values.into_iter().map(UiValue::F64).collect())
        }
    }

    fn adjust(
        &self,
        previous: &UiValue,
        index: usize,
        edit: SliderEdit,
    ) -> Option<(UiValue, usize)> {
        let mut values = self.values(previous);
        let old_value = *values.get(index)?;
        let raw = match edit {
            SliderEdit::Discrete(value) | SliderEdit::Pointer { value, .. } => value,
            SliderEdit::Revalidate => old_value,
        };
        if raw.is_nan() {
            return None;
        }
        let value = self.domain.snap(raw, self.decimal_scale);
        let gap = self.gap();
        let mut active = index;
        if matches!(self.collision, Collision::Push) {
            let lower = self.domain.min + index as f64 * gap;
            let upper = self.domain.max - (values.len() - 1 - index) as f64 * gap;
            values[index] = value.clamp(lower.min(upper), upper);
            for peer in (0..index).rev() {
                values[peer] = values[peer]
                    .min(values[peer + 1] - gap)
                    .max(self.domain.min);
            }
            for peer in index + 1..values.len() {
                values[peer] = values[peer]
                    .max(values[peer - 1] + gap)
                    .min(self.domain.max);
            }
        } else {
            if self.collision == Collision::Swap {
                let (direction, pointer) = match edit {
                    SliderEdit::Discrete(_) => (value.partial_cmp(&old_value)?, None),
                    SliderEdit::Pointer { previous, .. } => {
                        let previous = previous.map_or(old_value, |sample| {
                            self.domain.snap(sample, self.decimal_scale)
                        });
                        (value.partial_cmp(&previous)?, Some(raw))
                    }
                    SliderEdit::Revalidate => (Ordering::Equal, None),
                };
                values.remove(index);
                // The spacing clamp may place the thumb beyond the sampled value. Use
                // sample motion to cross peers, holding ownership throughout the same tick.
                active = match direction {
                    Ordering::Greater => index.max(values.partition_point(|peer| {
                        *peer < value || *peer == value && pointer.is_none_or(|raw| raw > *peer)
                    })),
                    Ordering::Less => index.min(values.partition_point(|peer| {
                        *peer < value || *peer == value && pointer.is_some_and(|raw| raw >= *peer)
                    })),
                    Ordering::Equal => index,
                };
                values.insert(active, old_value);
            }
            let lower = active
                .checked_sub(1)
                .map_or(self.domain.min, |peer| values[peer] + gap);
            let upper = values
                .get(active + 1)
                .map_or(self.domain.max, |peer| *peer - gap);
            if lower > upper && matches!(self.collision, Collision::Swap) {
                let mut values = self.values(previous);
                let lower = index
                    .checked_sub(1)
                    .map_or(self.domain.min, |peer| values[peer] + gap);
                let upper = values
                    .get(index + 1)
                    .map_or(self.domain.max, |peer| *peer - gap);
                values[index] = value.clamp(lower.min(old_value), upper.max(old_value));
                return Some((self.encode(values, previous), index));
            }
            values[active] = value.clamp(lower.min(upper), upper);
        }
        Some((self.encode(values, previous), active))
    }

    fn edge(&self, previous: &UiValue, node: NodeId, end: bool) -> Option<(NodeId, UiValue)> {
        let index = self.thumbs.iter().position(|&thumb| thumb == node)?;
        if !matches!(self.collision, Collision::None) {
            let boundary = if end {
                self.domain.max
            } else {
                self.domain.min
            };
            let (next, active) = self.adjust(previous, index, SliderEdit::Discrete(boundary))?;
            return Some((self.thumbs[active], next));
        }
        let mut values = self.values(previous);
        let domain = self.neighbor_domain(&values, index);
        values[index] = if end { domain.max } else { domain.min };
        Some((node, self.encode(values, previous)))
    }
}

#[derive(Debug, Default)]
struct Split {
    minimum: [f64; 2],
    maximum: [Option<f64>; 2],
    reset: f64,
    extent: Option<f64>,
    backwards: bool,
    accepted: Option<(u32, f64)>,
    collapsed: bool,
    last_expanded: Option<f64>,
    layout: Option<Box<SplitLayout>>,
}

#[derive(Debug)]
struct SplitLayout {
    axis: Orientation,
    topology: Option<LayoutOverride<Option<ContainerTopology>>>,
    handle: Option<OccupantId>,
    panes: [Option<LayoutOverride<Option<AxisSizing>>>; 2],
}

#[derive(Debug)]
struct LayoutOverride<T> {
    occupant: OccupantId,
    authored: T,
    applied: T,
}

impl<T: Copy + PartialEq> LayoutOverride<T> {
    fn apply(
        active: &mut Option<Self>,
        tree: &mut UiTree,
        target: Option<NodeId>,
        field: impl Fn(&mut fret_core::NodeStyle) -> &mut T,
        next: T,
    ) {
        let occupant = target.and_then(|node| tree.occupant_id(node));
        if active.as_ref().is_some_and(|old| Some(old.occupant) != occupant) {
            Self::clear(active, tree, &field);
        }
        let Some(occupant) = occupant else {
            return;
        };
        let Some(mut style) = tree.style(occupant.node) else {
            return;
        };
        let current = *field(&mut style);
        let authored = active
            .as_ref()
            .filter(|old| old.applied == current)
            .map_or(current, |old| old.authored);
        if current != next {
            let _ = tree.node_mut(occupant.node).and_then(|mut node| {
                node.edit_style(|style| *field(style) = next)
            });
        }
        *active = (authored != next).then_some(Self { occupant, authored, applied: next });
    }

    fn clear(
        active: &mut Option<Self>,
        tree: &mut UiTree,
        field: impl Fn(&mut fret_core::NodeStyle) -> &mut T,
    ) {
        if let Some(old) = active.take()
            && old.occupant.is_live_in(tree)
            && tree.style(old.occupant.node).is_some_and(|mut style| *field(&mut style) == old.applied)
        {
            let _ = tree.node_mut(old.occupant.node).and_then(|mut node| {
                node.edit_style(|style| *field(style) = old.authored)
            });
        }
    }
}

fn axis_field(axis: Orientation, style: &mut fret_core::NodeStyle) -> &mut Option<AxisSizing> {
    match axis {
        Orientation::Horizontal => &mut style.w,
        Orientation::Vertical => &mut style.h,
    }
}

impl SplitLayout {
    fn clear_panes(&mut self, tree: &mut UiTree) {
        for pane in &mut self.panes {
            LayoutOverride::clear(pane, tree, |style| axis_field(self.axis, style));
        }
    }
}

impl Split {
    fn observe(&mut self, generation: u32, ratio: f64, step: f64) {
        if self.accepted == Some((generation, ratio)) {
            return;
        }
        if self
            .accepted
            .is_some_and(|(previous, _)| previous != generation)
        {
            self.last_expanded = None;
        }
        self.accepted = Some((generation, ratio));
        self.collapsed = ratio <= self.domain(step).min;
        if !self.collapsed {
            self.last_expanded = Some(ratio);
        }
    }

    fn numeric(&self, step: f64, ratio: f64) -> SemanticsNumeric {
        let domain = self.domain(step);
        let collapsed = self.collapsed && self.accepted.is_some_and(|(_, value)| value == ratio);
        domain.numeric(if collapsed { domain.min } else { ratio })
    }

    fn scaled_minima(&self) -> Option<(f64, [f64; 2])> {
        let extent = self.extent?;
        let [first, second] = self.minimum;
        if first + second <= extent {
            return None;
        }
        let largest = first.max(second);
        let ratio = (first / largest) / (first / largest + second / largest);
        let first = extent * ratio;
        Some((ratio, [first, extent - first]))
    }

    fn domain(&self, step: f64) -> Domain {
        let mut domain = Domain {
            min: 0.0,
            max: 1.0,
            step,
        };
        let Some(extent) = self.extent else {
            return domain;
        };
        if let Some((ratio, _)) = self.scaled_minima() {
            domain.min = ratio;
            domain.max = ratio;
        } else if extent == 0.0 {
            domain.max = domain.min;
        } else {
            let [first_max, second_max] = self.maximum.map(|max| max.unwrap_or(extent));
            domain.min = (self.minimum[0].max(extent - second_max) / extent).clamp(0.0, 1.0);
            domain.max = (first_max.min(extent - self.minimum[1]) / extent).clamp(domain.min, 1.0);
        }
        domain
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Scroll {
    offset: f64,
    limit: f64,
    page: f64,
}

impl Scroll {
    fn from_viewport(tree: &UiTree, viewport: NodeId, axis: Orientation) -> Self {
        let Some(rect) = tree.scroll_viewport_rect(viewport) else {
            return Self::default();
        };
        let index = axis_index(axis);
        Self {
            offset: f64::from(tree.scroll_offset(viewport)[index]),
            limit: f64::from(tree.scroll_limit(viewport)[index]),
            page: f64::from(segment(rect, axis)[1]),
        }
    }

    fn domain(self, step: f64) -> Domain {
        Domain {
            min: self.limit.min(0.0),
            max: self.limit.max(0.0),
            step,
        }
    }

    fn visible(self) -> f64 {
        let content = self.page + self.limit.abs();
        if content > 0.0 {
            self.page / content
        } else {
            1.0
        }
    }

    fn overflow(self) -> [bool; 2] {
        let offset = self.offset.clamp(self.limit.min(0.0), self.limit.max(0.0));
        [offset != 0.0, offset != self.limit]
    }
}

#[derive(Debug)]
enum Model {
    Slider(Slider),
    Split(Split),
    Bar(ScrollBar),
    Area([Scroll; 2]),
}

#[derive(Debug, Default)]
struct ScrollBar {
    virtual_metrics: Scroll,
    current: Scroll,
}

#[derive(Debug)]
struct ScrollOverlay {
    visibility: Visibility,
    held: [bool; 2],
    idle: [Duration; 2],
}

#[derive(Debug, Clone, Copy)]
enum Visibility {
    Always,
    Hover,
    Scrolling,
}

impl ScrollOverlay {
    #[expect(
        clippy::too_many_arguments,
        reason = "Scroll overlay projection receives both tracked parts and their axis metrics"
    )]
    fn project(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        index: usize,
        [track, thumb]: [Option<NodeId>; 2],
        scroll: Scroll,
        moved: bool,
        dragging: bool,
    ) {
        if track.is_none() && thumb.is_none() {
            self.observe(index, Scroll::default(), false, false);
            return;
        }
        let held = match self.visibility {
            Visibility::Always => true,
            Visibility::Hover => tree.pseudo_state(root).contains(P::HOVERED),
            Visibility::Scrolling => track
                .into_iter()
                .chain(thumb)
                .any(|node| tree.pseudo_state(node).contains(P::HOVERED)),
        } || thumb
            .is_some_and(|node| tree.pseudo_state(node).contains(P::FOCUS_VISIBLE))
            || dragging;
        self.observe(index, scroll, moved, held);
        let opacity = self.opacity(index, tree.reduced_motion());
        // Nested thumbs inherit opacity from their tracks.
        let separate_thumb = thumb.filter(|&node| track.is_none() || tree.parent(node) != track);
        for bar in track.into_iter().chain(separate_thumb) {
            project_scroll_opacity(tree, bar, opacity);
        }
    }

    fn observe(&mut self, index: usize, scroll: Scroll, moved: bool, held: bool) {
        self.idle[index] = if scroll.limit == 0.0 {
            SCROLL_HIDDEN
        } else if held || self.held[index] || moved {
            Duration::ZERO
        } else {
            self.idle[index]
        };
        self.held[index] = held && scroll.limit != 0.0;
    }

    fn opacity(&self, index: usize, reduced_motion: bool) -> f32 {
        if self.held[index] || self.idle[index] < SCROLL_IDLE {
            1.0
        } else if reduced_motion {
            0.0
        } else {
            SCROLL_HIDDEN.saturating_sub(self.idle[index]).as_secs_f32() / SCROLL_FADE.as_secs_f32()
        }
    }

    fn fading(&self, reduced_motion: bool) -> bool {
        let end = if reduced_motion {
            SCROLL_IDLE
        } else {
            SCROLL_HIDDEN
        };
        (0..2).any(|index| !self.held[index] && self.idle[index] < end)
    }
}

#[derive(Clone, Copy, Debug)]
struct Drag {
    lease: PointerLease,
    original_target: NodeId,
    axis: Orientation,
    base: f64,
    grab: f64,
    point: [f32; 2],
    candidate: ArenaCandidateId,
    capture: RangeCapture,
    viewport: Option<(NodeId, u64)>,
    scroll_lease: Option<ScrollWriteLease>,
    track: NodeId,
    slider_sample: Option<f64>,
    slider_revalidate: bool,
}

impl Drag {
    fn target(self) -> NodeId {
        self.lease.owner.node
    }

    fn capture_owner(self) -> OccupantId {
        match self.capture {
            RangeCapture::Pending { pressed, .. } => pressed,
            RangeCapture::Editing => self.lease.owner,
        }
    }

    fn retire(self, tree: &mut UiTree) {
        if self.lease.capture_token.is_some() {
            self.lease.release(tree);
        } else {
            self.lease.cancel_candidate(tree, self.candidate);
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum RangeCapture {
    Pending {
        pressed: OccupantId,
        track_tap: bool,
    },
    Editing,
}

#[derive(Clone, Copy)]
struct Target {
    node: NodeId,
    axis: Orientation,
}

struct RangePress {
    hit: OccupantId,
    target: Target,
    track: NodeId,
    base: f64,
    grab: f64,
    viewport: Option<(NodeId, u64)>,
    spec: GestureSpec,
    immediate: bool,
    track_tap: bool,
}

impl RangePress {
    fn drag(self, lease: PointerLease, point: [f32; 2], candidate: ArenaCandidateId) -> Drag {
        Drag {
            lease,
            original_target: self.target.node,
            axis: self.target.axis,
            base: self.base,
            grab: self.grab,
            point,
            candidate,
            capture: RangeCapture::Pending {
                pressed: self.hit,
                track_tap: self.track_tap,
            },
            viewport: self.viewport,
            scroll_lease: None,
            track: self.track,
            slider_sample: None,
            slider_revalidate: false,
        }
    }
}

#[derive(Clone, Copy)]
struct TrackGeometry {
    node: NodeId,
    start: f64,
    travel: f64,
}

impl TrackGeometry {
    fn coordinate(self, tree: &UiTree, axis: Orientation, point: [f32; 2]) -> Option<f64> {
        let value = f64::from(tree.layout_point(self.node, point)?[axis_index(axis)]);
        value.is_finite().then_some(value)
    }
}

#[derive(Debug)]
pub(crate) struct Range {
    model: Model,
    overlay: Option<ScrollOverlay>,
    axis: Orientation,
    step: f64,
    min_thumb: f64,
    drag: Option<Drag>,
}

impl Range {
    pub fn new(kind: ControlKind) -> Self {
        let (model, axis, step) = match kind {
            ControlKind::Slider => (
                Model::Slider(Slider {
                    domain: Domain {
                        min: 0.0,
                        max: 100.0,
                        step: 1.0,
                    },
                    decimal_scale: Some(1.0),
                    collision: Collision::None,
                    gap_steps: 0.0,
                    large_step: 10.0,
                    thumbs: SmallVec::new(),
                    pending_focus: None,
                }),
                Orientation::Horizontal,
                1.0,
            ),
            ControlKind::SplitPane => (
                Model::Split(Split {
                    reset: 0.5,
                    ..Default::default()
                }),
                Orientation::Horizontal,
                0.05,
            ),
            ControlKind::ScrollBar => (
                Model::Bar(ScrollBar::default()),
                Orientation::Vertical,
                40.0,
            ),
            ControlKind::ScrollArea => (
                Model::Area([Scroll::default(); 2]),
                Orientation::Vertical,
                40.0,
            ),
            _ => unreachable!("non-range control kind"),
        };
        Self {
            model,
            overlay: None,
            axis,
            step,
            min_thumb: 0.0,
            drag: None,
        }
    }

    pub fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        let number = |name| scalar(&prop(name));
        let step = number("step").filter(|value| *value > 0.0);
        self.min_thumb = number("min-thumb-length").unwrap_or_default().max(0.0);
        if matches!(self.model, Model::Bar(_) | Model::Area(_)) {
            let visibility = prop("visibility");
            if visibility.as_str().is_some() || self.overlay.is_some() {
                let visibility = match visibility.as_str() {
                    Some("hover") => Visibility::Hover,
                    Some("scrolling") => Visibility::Scrolling,
                    _ => Visibility::Always,
                };
                self.overlay
                    .get_or_insert(ScrollOverlay {
                        visibility,
                        held: [false; 2],
                        idle: [SCROLL_HIDDEN; 2],
                    })
                    .visibility = visibility;
            }
        }
        self.axis = match prop("orientation").as_str() {
            Some("vertical") => Orientation::Vertical,
            Some("horizontal") => Orientation::Horizontal,
            _ if matches!(self.model, Model::Bar(_) | Model::Area(_)) => Orientation::Vertical,
            _ => Orientation::Horizontal,
        };
        self.step = match &mut self.model {
            Model::Slider(slider) => {
                let previous = (slider.domain, slider.gap_steps, slider.collision);
                let [min, max] = crate::controls::drag_number::numeric_bounds(&prop);
                let min = min.unwrap_or(0.0);
                let max = max.unwrap_or(100.0).max(min);
                let max = if (max - min).is_finite() { max } else { min };
                let step = step.unwrap_or_else(|| {
                    if max > min {
                        ((max - min) * 0.01).max(f64::MIN_POSITIVE)
                    } else {
                        1.0
                    }
                });
                slider.domain = Domain { min, max, step };
                slider.decimal_scale = slider.domain.decimal_scale();
                slider.large_step = number("large-step")
                    .filter(|step| *step > 0.0)
                    .unwrap_or_else(|| (step * 10.0).min(f64::MAX));
                slider.gap_steps = number("min-steps-between-values")
                    .unwrap_or_default()
                    .max(0.0)
                    .floor();
                slider.collision = match prop("collision").as_str() {
                    Some("push") => Collision::Push,
                    Some("swap") => Collision::Swap,
                    _ => Collision::None,
                };
                if let Some(drag) = &mut self.drag
                    && previous != (slider.domain, slider.gap_steps, slider.collision)
                {
                    drag.slider_sample = None;
                    drag.slider_revalidate = true;
                }
                step
            }
            Model::Split(split) => {
                split.minimum = [number("min-first"), number("min-second")]
                    .map(|value| value.unwrap_or_default().max(0.0));
                split.maximum = [number("max-first"), number("max-second")];
                for (maximum, minimum) in split.maximum.iter_mut().zip(split.minimum) {
                    *maximum = maximum.map(|value| value.max(minimum));
                }
                split.reset = number("reset-ratio").unwrap_or(0.5).clamp(0.0, 1.0);
                step.unwrap_or(0.05)
            }
            Model::Bar(bar) => {
                let scroll = &mut bar.virtual_metrics;
                scroll.page = number("viewport-size").unwrap_or_default().max(0.0);
                scroll.limit = (number("content-size").unwrap_or_default() - scroll.page).max(0.0);
                step.unwrap_or(40.0)
            }
            Model::Area(_) => step.unwrap_or(40.0),
        };
    }

    pub fn default_value(&self) -> UiValue {
        match &self.model {
            Model::Slider(slider) => slider.encode(slider.values(&UiValue::Null), &UiValue::Null),
            Model::Split(_) => UiValue::F64(0.5),
            Model::Bar(_) => UiValue::F64(0.0),
            Model::Area(_) => UiValue::Null,
        }
    }

    pub fn accepts(&self, value: &UiValue) -> bool {
        match &self.model {
            Model::Slider(slider) => {
                let count = slider.thumbs.len().max(1);
                value.as_list().map_or_else(
                    || count == 1 && scalar(value).is_some(),
                    |values| {
                        values.len() == count && values.iter().all(|value| scalar(value).is_some())
                    },
                )
            }
            Model::Split(_) | Model::Bar(_) => scalar(value).is_some(),
            Model::Area(_) => *value == UiValue::Null,
        }
    }

    fn sync(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        parts: &[crate::PartBinding],
        value: &UiValue,
    ) {
        let part = |name| {
            parts
                .iter()
                .find(|binding| binding.owner.part == name)
                .map(|binding| binding.node)
        };
        match &mut self.model {
            Model::Slider(slider) => {
                for thumb in slider.thumbs.iter().copied().chain(part(FILL)) {
                    absolute(tree, thumb);
                }
            }
            Model::Split(split) => {
                split.backwards = horizontal_reversed(self.axis, is_rtl(tree, root));
                let ratio = split.numeric(self.step, scalar(value).unwrap_or(0.5)).value;
                let minima = split
                    .scaled_minima()
                    .map_or(split.minimum, |(_, minima)| minima);
                let layout = split.layout.get_or_insert_with(|| Box::new(SplitLayout {
                    axis: self.axis,
                    topology: None,
                    handle: None,
                    panes: [None, None],
                }));
                if layout.axis != self.axis {
                    layout.clear_panes(tree);
                    layout.axis = self.axis;
                }
                let topology = match self.axis {
                    Orientation::Horizontal => ContainerTopology::Row,
                    Orientation::Vertical => ContainerTopology::Col,
                };
                let topology = if tree.style(root).is_some_and(|style| {
                    style.topology == Some(ContainerTopology::Flow)
                        && style.flex_direction
                            == match self.axis {
                                Orientation::Horizontal => FlexDirection::Row,
                                Orientation::Vertical => FlexDirection::Column,
                            }
                }) {
                    ContainerTopology::Flow
                } else {
                    topology
                };
                LayoutOverride::apply(
                    &mut layout.topology,
                    tree,
                    Some(root),
                    |style| &mut style.topology,
                    Some(topology),
                );
                let handle = part(HANDLE).and_then(|node| tree.occupant_id(node));
                if layout.handle != handle {
                    clear_split_cursor(&mut layout.handle, tree);
                    layout.handle = handle;
                }
                for (index, (pane, grow)) in [part(FIRST), part(SECOND)]
                    .into_iter()
                    .zip([ratio, 1.0 - ratio])
                    .enumerate()
                {
                    LayoutOverride::apply(
                        &mut layout.panes[index],
                        tree,
                        pane,
                        |style| axis_field(self.axis, style),
                        Some(pane_sizing(grow, minima[index], split.maximum[index])),
                    );
                }
            }
            Model::Bar(bar) => {
                let viewport = part(VIEWPORT);
                let track = part(TRACK);
                let thumb = part(THUMB);
                let scroll = if let Some(viewport) = viewport {
                    Scroll::from_viewport(tree, viewport, self.axis)
                } else {
                    let mut scroll = bar.virtual_metrics;
                    scroll.offset = scroll
                        .domain(self.step)
                        .numeric(scalar(value).unwrap_or_default())
                        .value;
                    scroll
                };
                prepare_scroll_parts(tree, viewport, track, thumb);
                if let Some(overlay) = &mut self.overlay {
                    overlay.project(
                        tree,
                        root,
                        0,
                        [track, thumb],
                        scroll,
                        scroll.offset != bar.current.offset,
                        self.drag.is_some(),
                    );
                }
                bar.current = scroll;
            }
            Model::Area(axes) => {
                let viewport = part(VIEWPORT);
                for (index, &axis) in AXES.iter().enumerate() {
                    let scroll = viewport.map_or_else(Scroll::default, |viewport| {
                        Scroll::from_viewport(tree, viewport, axis)
                    });
                    let track = part(AREA_TRACKS[index]);
                    let thumb = part(AREA_THUMBS[index]);
                    prepare_scroll_parts(tree, viewport, track, thumb);
                    if let Some(overlay) = &mut self.overlay {
                        overlay.project(
                            tree,
                            root,
                            index,
                            [track, thumb],
                            scroll,
                            scroll.offset != axes[index].offset,
                            self.drag.is_some_and(|drag| drag.axis == axis),
                        );
                    }
                    axes[index] = scroll;
                }
            }
        }
    }

    pub(crate) fn clear_part_layout(&mut self, tree: &mut UiTree, part: PartId) {
        if let Model::Split(split) = &mut self.model
            && let Some(layout) = &mut split.layout
        {
            let axis = layout.axis;
            let pane = match part {
                FIRST => &mut layout.panes[0],
                SECOND => &mut layout.panes[1],
                HANDLE => return clear_split_cursor(&mut layout.handle, tree),
                _ => return,
            };
            LayoutOverride::clear(pane, tree, |style| axis_field(axis, style));
        }
    }

    pub(crate) fn clear_layout(&mut self, tree: &mut UiTree) {
        if let Model::Split(split) = &mut self.model {
            split.extent = None;
            if let Some(mut layout) = split.layout.take() {
                clear_split_cursor(&mut layout.handle, tree);
                layout.clear_panes(tree);
                LayoutOverride::clear(&mut layout.topology, tree, |style| &mut style.topology);
            }
        }
    }

    pub fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        let root = control.root;
        let mut projection = self.projection(control, None, self.axis);
        match &self.model {
            Model::Bar(bar) => overflow_attrs(&mut projection, bar.current.overflow()),
            Model::Area(axes) => {
                projection.semantics.orientation = None;
                overflow_attrs(&mut projection, combined_edges(axes));
            }
            _ => {}
        }
        projector.project(tree, control.spec, root, None, projection);

        match &self.model {
            Model::Slider(slider) => {
                let Some(track) = control.part(TRACK) else {
                    return;
                };
                let values = slider.values(control.displayed_value());
                let reversed = self.reversed(tree, track);
                let bounds = tree.bounds(track);
                let visual_fraction = |value| {
                    let fraction = slider.domain.fraction(value);
                    if reversed { 1.0 - fraction } else { fraction }
                };
                self.project_part(
                    projector, tree, control, TRACK, track, self.axis, None, None,
                );
                let numeric_values = slider.values(&control.accepted);
                let mut centers = [None; 2];
                for (index, thumb) in slider.thumbs.iter().copied().enumerate() {
                    let numeric = slider.numeric(&numeric_values, index);
                    self.project_part(
                        projector,
                        tree,
                        control,
                        THUMB,
                        thumb,
                        self.axis,
                        Some(numeric),
                        None,
                    );
                    if let Some(rect) = bounds {
                        let center = place_thumb(
                            tree,
                            thumb,
                            self.axis,
                            rect,
                            visual_fraction(values[index]),
                            None,
                        );
                        if index == 0 {
                            centers[0] = center;
                        }
                        if index == slider.thumbs.len() - 1 {
                            centers[1] = center;
                        }
                    }
                }
                if let Some(fill) = control.part(FILL) {
                    self.project_part(projector, tree, control, FILL, fill, self.axis, None, None);
                    if let (Some(rect), [Some(first), Some(last)]) = (bounds, centers) {
                        let start = if values.len() == 1 {
                            let [start, extent] = segment(rect, self.axis);
                            if reversed { start + extent } else { start }
                        } else {
                            first
                        };
                        place_fill(tree, fill, self.axis, rect, [start, last]);
                    }
                }
            }
            Model::Split(split) => {
                if let Some(handle) = control.part(HANDLE) {
                    let value = scalar(&control.accepted).unwrap_or(0.5);
                    self.project_part(
                        projector,
                        tree,
                        control,
                        HANDLE,
                        handle,
                        self.axis,
                        Some(split.numeric(self.step, value)),
                        None,
                    );
                }
            }
            Model::Bar(bar) => {
                let viewport = control.part(VIEWPORT);
                if let Some(viewport) = viewport {
                    self.project_viewport(
                        projector,
                        tree,
                        control,
                        viewport,
                        bar.current.overflow(),
                    );
                }
                self.project_bar(
                    projector,
                    tree,
                    control,
                    BarParts {
                        axis: self.axis,
                        track: TRACK,
                        thumb: THUMB,
                    },
                    bar.current,
                    viewport
                        .is_none()
                        .then(|| scalar(&control.accepted))
                        .flatten(),
                );
            }
            Model::Area(axes) => {
                if let Some(viewport) = control.part(VIEWPORT) {
                    let overflow = combined_edges(axes);
                    let focus = if overflow.contains(&true) {
                        FocusMode::All
                    } else {
                        FocusMode::None
                    };
                    tree.set_control_focus_mode(viewport, Some(focus));
                    self.project_viewport(projector, tree, control, viewport, overflow);
                }
                for (index, &axis) in AXES.iter().enumerate() {
                    self.project_bar(
                        projector,
                        tree,
                        control,
                        BarParts {
                            axis,
                            track: AREA_TRACKS[index],
                            thumb: AREA_THUMBS[index],
                        },
                        axes[index],
                        None,
                    );
                }
            }
        }
    }

    fn project_viewport(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
        viewport: NodeId,
        overflow: [bool; 2],
    ) {
        let mut projection = self.projection(control, Some(viewport), self.axis);
        projection.semantics.orientation = None;
        overflow_attrs(&mut projection, overflow);
        projector.project(tree, control.spec, viewport, Some(VIEWPORT), projection);
    }

    fn reversed(&self, tree: &UiTree, track: NodeId) -> bool {
        track_reversed(self.axis, is_rtl(tree, track))
    }

    fn projection(
        &self,
        control: &ControlState,
        part: Option<NodeId>,
        axis: Orientation,
    ) -> Projection {
        let mut projection = Projection {
            pseudo: control.projected_state(),
            active: self.drag.is_some_and(|drag| {
                matches!(drag.capture, RangeCapture::Editing)
                    && part.is_none_or(|part| part == drag.target())
            }),
            ..Default::default()
        };
        projection.semantics.orientation = Some(axis);
        projection
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Range parts project distinct numeric and scroll semantics"
    )]
    fn project_part(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
        role: PartId,
        part: NodeId,
        axis: Orientation,
        numeric: Option<SemanticsNumeric>,
        scroll: Option<Scroll>,
    ) {
        let mut projection = self.projection(control, Some(part), axis);
        let is_handle = matches!(role, THUMB | HANDLE) || AREA_THUMBS.contains(&role);
        let adjustable =
            control.writable() && numeric.is_some_and(|numeric| numeric.min < numeric.max);
        projection.semantics.numeric = numeric;
        if adjustable {
            projection.semantics.actions = NUMERIC_ACTIONS;
        }
        let keys = match &self.model {
            Model::Slider(_) => {
                ControlKeys::HORIZONTAL
                    | ControlKeys::VERTICAL
                    | ControlKeys::EDGES
                    | ControlKeys::PAGE
            }
            Model::Split(_) => {
                projection.semantics.orientation = Some(AXES[1 - axis_index(axis)]);
                projection.semantics.controls.extend(control.part(FIRST));
                let cursor = match axis {
                    Orientation::Horizontal => CursorIcon::EwResize,
                    Orientation::Vertical => CursorIcon::NsResize,
                };
                let authored = tree.style(part).and_then(|style| style.cursor);
                let interaction_cursor = if !adjustable {
                    authored.map(|_| CursorIcon::Default)
                } else if authored.is_some() {
                    None
                } else {
                    Some(cursor)
                };
                let _ = tree
                    .node_mut(part)
                    .and_then(|mut node| node.set_cursor(interaction_cursor));
                keys_for_axis(axis) | ControlKeys::EDGES | ControlKeys::ENTER
            }
            Model::Bar(_) | Model::Area(_) => {
                projection.semantics.controls.extend(control.part(VIEWPORT));
                keys_for_axis(axis) | ControlKeys::EDGES | ControlKeys::PAGE | ControlKeys::SPACE
            }
        };
        if let Some(scroll) = scroll {
            overflow_attrs(&mut projection, scroll.overflow());
        }
        if is_handle {
            let focusable = match &self.model {
                Model::Slider(slider) => slider.domain.min < slider.domain.max,
                _ => numeric.is_some_and(|numeric| numeric.min < numeric.max),
            };
            let focus = if focusable {
                FocusMode::All
            } else {
                FocusMode::None
            };
            set_focus_mode(tree, part, focus);
            tree.set_control_activation(part, focus != FocusMode::None);
            tree.set_control_keys(
                part,
                if adjustable {
                    keys
                } else {
                    ControlKeys::empty()
                },
            );
        }
        let slider = matches!(self.model, Model::Slider(_));
        if slider && matches!(role, THUMB | TRACK) {
            tree.set_strict_pointer_tap(part, true);
        }
        let touch_drag = !slider && (adjustable || role == TRACK || AREA_TRACKS.contains(&role));
        tree.set_touch_drag(part, control.writable() && touch_drag);
        projector.project(tree, control.spec, part, Some(role), projection);
    }

    fn project_bar(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
        parts: BarParts,
        scroll: Scroll,
        accepted: Option<f64>,
    ) {
        let axis = parts.axis;
        let track = control.part(parts.track);
        let thumb = control.part(parts.thumb);
        let viewport = control.part(VIEWPORT);
        let visible = viewport.is_none() || scroll.limit != 0.0;
        if let Some(track) = track {
            tree.set_control_hidden(track, !visible);
            self.project_part(
                projector,
                tree,
                control,
                parts.track,
                track,
                axis,
                None,
                Some(scroll),
            );
        }
        if let Some(thumb) = thumb {
            tree.set_control_hidden(thumb, !visible);
            let numeric = scroll
                .domain(self.step)
                .numeric(accepted.unwrap_or(scroll.offset));
            self.project_part(
                projector,
                tree,
                control,
                parts.thumb,
                thumb,
                axis,
                Some(numeric),
                Some(scroll),
            );
        }

        let bounds = if let Some(viewport) = viewport {
            let bar = track.or(thumb);
            bar.and_then(|bar| self.viewport_track(tree, control, viewport, bar, axis))
        } else {
            track.and_then(|track| tree.bounds(track))
        };
        if let Some(rect) = bounds {
            if let Some(track) = track.filter(|_| viewport.is_some() && visible) {
                set_bounds(tree, track, rect);
            }
            if let Some(thumb) = thumb.filter(|_| visible) {
                let fraction = scroll.domain(self.step).fraction(scroll.offset);
                let _ = place_thumb(
                    tree,
                    thumb,
                    axis,
                    rect,
                    fraction,
                    Some((scroll.visible(), self.min_thumb)),
                );
            }
        }
    }

    fn target(&self, control: &ControlState, node: NodeId) -> Option<Target> {
        let axis = match &self.model {
            Model::Slider(slider) if slider.thumbs.contains(&node) => self.axis,
            Model::Split(_) if control.part(HANDLE) == Some(node) => self.axis,
            Model::Bar(_) if control.part(THUMB) == Some(node) => self.axis,
            Model::Area(_) => {
                AXES[AREA_THUMBS
                    .iter()
                    .position(|&part| control.part(part) == Some(node))?]
            }
            _ => return None,
        };
        Some(Target { node, axis })
    }

    fn track(&self, control: &ControlState, target: Target) -> Option<NodeId> {
        match &self.model {
            Model::Slider(_) | Model::Bar(_) => control.part(TRACK),
            Model::Split(_) => Some(control.root),
            Model::Area(_) => control
                .part(AREA_TRACKS[axis_index(target.axis)])
                .or(Some(target.node)),
        }
    }

    fn pick(
        &self,
        tree: &UiTree,
        control: &ControlState,
        hit: NodeId,
        point: [f32; 2],
        (surface, seat): (NodeId, SeatId),
    ) -> Option<Target> {
        if let Some(target) = self.target(control, hit) {
            return Some(target);
        }
        match &self.model {
            Model::Slider(slider) if control.part(TRACK) == Some(hit) => {
                let axis = self.axis;
                let coordinate = tree.layout_point(hit, point)?[axis_index(axis)];
                let values = slider.values(control.displayed_value());
                let reversed = self.reversed(tree, hit);
                let node = slider
                    .thumbs
                    .iter()
                    .enumerate()
                    .filter_map(|(index, &thumb)| {
                        let domain = slider.numeric(&values, index);
                        if domain.min >= domain.max
                            || !tree.can_interact_for_seat(surface, seat, thumb, Interaction::Edit)
                        {
                            return None;
                        }
                        let [start, length] = segment(tree.bounds(thumb)?, axis);
                        let delta = coordinate - (start + length * 0.5);
                        let upward = if delta == 0.0 {
                            values[index] < domain.max
                        } else {
                            (delta > 0.0) != reversed
                        };
                        let directional_order = if upward { usize::MAX - index } else { index };
                        Some((thumb, delta.abs(), directional_order))
                    })
                    .min_by(|left, right| left.1.total_cmp(&right.1).then(left.2.cmp(&right.2)))?
                    .0;
                Some(Target { node, axis })
            }
            Model::Bar(_) if control.part(TRACK) == Some(hit) => Some(Target {
                node: control.part(THUMB)?,
                axis: self.axis,
            }),
            Model::Area(_) => {
                let index = AREA_TRACKS
                    .iter()
                    .position(|&part| control.part(part) == Some(hit))?;
                Some(Target {
                    node: control.part(AREA_THUMBS[index])?,
                    axis: AXES[index],
                })
            }
            _ => None,
        }
    }

    fn viewport_track(
        &self,
        tree: &UiTree,
        control: &ControlState,
        viewport: NodeId,
        bar: NodeId,
        axis: Orientation,
    ) -> Option<Rect> {
        let bounds = area_track_bounds(tree, viewport, bar, axis)?;
        let Model::Area(axes) = &self.model else {
            return Some(bounds);
        };
        let other = 1 - axis_index(axis);
        if axes[other].limit == 0.0 {
            return Some(bounds);
        }
        let corner = control
            .part(AREA_TRACKS[other])
            .or_else(|| control.part(AREA_THUMBS[other]))
            .and_then(|part| area_track_bounds(tree, viewport, part, AXES[other]))
            .map_or(0.0, |rect| segment(rect, axis)[1]);
        let [start, length] = segment(bounds, axis);
        let inset = if horizontal_reversed(axis, is_rtl(tree, viewport)) {
            corner
        } else {
            0.0
        };
        Some(with_segment(
            bounds,
            axis,
            start + inset,
            (length - corner).max(0.0),
        ))
    }

    fn geometry(
        &self,
        tree: &UiTree,
        control: &ControlState,
        target: Target,
    ) -> Option<TrackGeometry> {
        let node = self.track(control, target)?;
        let (start, travel) = match &self.model {
            Model::Split(split) => (0.0, split.extent?),
            Model::Area(_) if node == target.node => {
                let track =
                    self.viewport_track(tree, control, control.part(VIEWPORT)?, node, target.axis)?;
                thumb_travel(tree, target, track)?
            }
            _ => thumb_travel(tree, target, tree.bounds(node)?)?,
        };
        (travel > 0.0).then_some(TrackGeometry {
            node,
            start,
            travel,
        })
    }

    fn numeric(&self, target: Target, value: &UiValue) -> Option<SemanticsNumeric> {
        Some(match &self.model {
            Model::Slider(slider) => {
                let index = slider
                    .thumbs
                    .iter()
                    .position(|&thumb| thumb == target.node)?;
                slider.numeric(&slider.values(value), index)
            }
            Model::Split(split) => split.numeric(self.step, scalar(value).unwrap_or(0.5)),
            Model::Bar(bar) => bar.current.domain(self.step).numeric(bar.current.offset),
            Model::Area(axes) => {
                let scroll = axes[axis_index(target.axis)];
                scroll.domain(self.step).numeric(scroll.offset)
            }
        })
    }

    fn adjust(
        &self,
        control: &ControlState,
        target: Target,
        value: f64,
    ) -> Option<(NodeId, UiValue)> {
        let previous = control.displayed_value();
        if let Model::Slider(slider) = &self.model {
            let index = slider
                .thumbs
                .iter()
                .position(|&thumb| thumb == target.node)?;
            let (next, active) = slider.adjust(previous, index, SliderEdit::Discrete(value))?;
            return Some((slider.thumbs[active], next));
        }
        let numeric = self.numeric(target, previous)?;
        (!value.is_nan()).then(|| {
            (
                target.node,
                UiValue::F64(value.clamp(numeric.min, numeric.max)),
            )
        })
    }

    fn pointer_value(
        &self,
        tree: &UiTree,
        control: &ControlState,
        drag: &mut Drag,
        point: [f32; 2],
        revalidate: bool,
    ) -> Option<(NodeId, UiValue)> {
        let target = Target {
            node: drag.target(),
            axis: drag.axis,
        };
        if revalidate && let Model::Slider(slider) = &self.model {
            let index = slider.thumbs.iter().position(|&node| node == target.node)?;
            let (next, active) =
                slider.adjust(control.displayed_value(), index, SliderEdit::Revalidate)?;
            drag.slider_revalidate = false;
            return Some((slider.thumbs[active], next));
        }
        let geometry = self.geometry(tree, control, target)?;
        let coordinate = geometry.coordinate(tree, target.axis, point)?;
        let fraction = (coordinate - drag.grab - geometry.start) / geometry.travel;
        let value = match &self.model {
            Model::Slider(slider) => {
                let index = slider.thumbs.iter().position(|&node| node == target.node)?;
                let value = slider.domain.at(if self.reversed(tree, geometry.node) {
                    1.0 - fraction
                } else {
                    fraction
                });
                let edit = SliderEdit::Pointer {
                    value,
                    previous: drag.slider_sample,
                };
                let (next, active) = slider.adjust(control.displayed_value(), index, edit)?;
                drag.slider_sample = Some(value);
                drag.slider_revalidate = false;
                return Some((slider.thumbs[active], next));
            }
            Model::Split(split) => {
                drag.base + fraction * f64::from(drag_sign(target.axis, split.backwards))
            }
            Model::Bar(bar) => bar.current.domain(self.step).at(fraction),
            Model::Area(axes) => axes[axis_index(target.axis)].domain(self.step).at(fraction),
        };
        self.adjust(control, target, value)
    }

    fn key_value(
        &self,
        tree: &UiTree,
        control: &ControlState,
        target: Target,
        key: &KeyCode,
        shift: bool,
    ) -> Option<(NodeId, UiValue)> {
        use KeyCode::{Arrow, End, Home, PageDown, PageUp};
        use NavDirection::{Down, Left, Right, Up};
        let numeric = self.numeric(target, control.displayed_value())?;
        if let Model::Slider(slider) = &self.model
            && matches!(key, Home | End)
        {
            return slider.edge(control.displayed_value(), target.node, *key == End);
        }
        if let Model::Split(split) = &self.model
            && matches!(key, KeyCode::Enter | KeyCode::NumpadEnter)
        {
            let value = if numeric.value > numeric.min {
                numeric.min
            } else {
                split
                    .last_expanded
                    .filter(|value| *value > numeric.min)
                    .or_else(|| (split.reset > numeric.min).then_some(split.reset))
                    .unwrap_or(numeric.max)
            };
            return self.adjust(control, target, value);
        }
        let scroll = match &self.model {
            Model::Bar(bar) => Some(bar.current),
            Model::Area(axes) => Some(axes[axis_index(target.axis)]),
            _ => None,
        };
        if let Some(scroll) = scroll
            && let Some(value) =
                key.scroll_page_offset(numeric.value, scroll.limit, scroll.page, shift)
        {
            return self.adjust(control, target, value);
        }
        let sign = match (&self.model, key) {
            (_, Home) => return self.adjust(control, target, numeric.min),
            (_, End) => return self.adjust(control, target, numeric.max),
            (Model::Slider(_), Arrow(Up)) => 1.0,
            (Model::Slider(_), Arrow(Down)) => -1.0,
            (Model::Slider(_), Arrow(direction @ (Right | Left))) => f64::from(inline_step(
                *direction,
                horizontal_reversed(target.axis, is_rtl(tree, control.part(TRACK)?)),
            )?),
            (Model::Slider(_), PageUp) => 1.0,
            (Model::Slider(_), PageDown) => -1.0,
            (Model::Split(split), Arrow(direction)) => {
                f64::from(axis_step(target.axis, *direction, split.backwards)?)
            }
            (Model::Bar(_) | Model::Area(_), Arrow(direction)) => {
                f64::from(axis_step(target.axis, *direction, false)?)
            }
            _ => return None,
        };
        let step = match &self.model {
            Model::Slider(slider) if matches!(key, PageUp | PageDown) || shift => {
                slider.large_step.max(numeric.step)
            }
            _ => numeric.step,
        };
        self.adjust(control, target, numeric.value + step * sign)
    }

    pub fn semantic(
        &self,
        control: &ControlState,
        target: NodeId,
        request: SemanticActionRequest,
    ) -> Option<(NodeId, UiValue)> {
        let target = self.target(control, target)?;
        let numeric = self.numeric(target, &control.accepted)?;
        let value = match (request.action, request.numeric) {
            (A::INCREMENT | A::DECREMENT, Some(value)) if value.is_finite() => value,
            _ => numeric.action_value(request.action, request.numeric)?,
        };
        if let Model::Slider(slider) = &self.model
            && (value <= numeric.min || value >= numeric.max)
        {
            return slider.edge(control.displayed_value(), target.node, value >= numeric.max);
        }
        self.adjust(control, target, value)
    }
}

#[derive(Clone, Copy)]
struct BarParts {
    axis: Orientation,
    track: PartId,
    thumb: PartId,
}

fn keys_for_axis(axis: Orientation) -> ControlKeys {
    match axis {
        Orientation::Horizontal => ControlKeys::HORIZONTAL,
        Orientation::Vertical => ControlKeys::VERTICAL,
    }
}

fn thumb_travel(tree: &UiTree, target: Target, track: Rect) -> Option<(f64, f64)> {
    let [start, extent] = segment(track, target.axis);
    let [_, length] = segment(tree.bounds(target.node)?, target.axis);
    Some((
        f64::from(start) + f64::from(length) * 0.5,
        f64::from(extent - length),
    ))
}

fn overflow_attrs(projection: &mut Projection, [start, end]: [bool; 2]) {
    if start {
        projection.attr("data-overflow-start", "true");
    }
    if end {
        projection.attr("data-overflow-end", "true");
    }
}

fn combined_edges(scrolls: &[Scroll; 2]) -> [bool; 2] {
    let [horizontal, vertical] = scrolls.map(Scroll::overflow);
    [horizontal[0] || vertical[0], horizontal[1] || vertical[1]]
}

fn prepare_scroll_parts(
    tree: &mut UiTree,
    viewport: Option<NodeId>,
    track: Option<NodeId>,
    thumb: Option<NodeId>,
) {
    for bar in track.into_iter().chain(thumb) {
        if viewport.is_some() || Some(bar) == thumb {
            absolute(tree, bar);
        }
        tree.set_wheel_scroll_target(bar, viewport);
    }
}

fn project_scroll_opacity(tree: &mut UiTree, node: NodeId, opacity: f32) {
    let filter = if opacity > 0.0 {
        PointerFilter::Pass
    } else {
        PointerFilter::IgnoreTree
    };
    if tree
        .style(node)
        .is_some_and(|style| style.opacity != opacity || style.pointer_filter != filter)
    {
        let _ = tree.node_mut(node).and_then(|mut node| {
            node.edit_style(|style| {
                style.opacity = opacity;
                style.pointer_filter = filter;
            })
        });
    }
}

fn absolute(tree: &mut UiTree, node: NodeId) {
    if tree
        .style(node)
        .is_some_and(|style| style.position != Position::Absolute)
    {
        let _ = tree
            .node_mut(node)
            .and_then(|mut node| node.edit_style(|style| style.position = Position::Absolute));
    }
}

fn set_focus_mode(tree: &mut UiTree, node: NodeId, focus: FocusMode) {
    if tree.focus_mode(node) != focus {
        let _ = tree
            .node_mut(node)
            .and_then(|mut node| node.edit_style(|style| style.focus_mode = focus));
    }
}

fn resolve_length(length: Length, extent: f32) -> f32 {
    match length {
        Length::Px(value) => value,
        Length::Percent(value) => extent * (value / 100.0),
        _ => 0.0,
    }
}

fn pane_sizing(grow: f64, minimum: f64, maximum: Option<f64>) -> AxisSizing {
    let pixels = |value: f64| Length::Px(value.min(f64::from(f32::MAX)) as f32);
    AxisSizing::ClampFr {
        min: pixels(minimum),
        fr: (grow * 2.0) as f32,
        max: maximum.map(pixels),
    }
}

fn clear_split_cursor(handle: &mut Option<OccupantId>, tree: &mut UiTree) {
    if let Some(handle) = handle.take()
        && handle.is_live_in(tree)
        && let Ok(mut node) = tree.node_mut(handle.node)
    {
        let _ = node.set_cursor(None);
    }
}

fn area_track_bounds(
    tree: &UiTree,
    viewport_node: NodeId,
    bar: NodeId,
    axis: Orientation,
) -> Option<Rect> {
    let parent = tree.parent(viewport_node)?;
    let origin = tree.bounds(parent)?;
    let affine = tree.parent_affine(viewport_node, Some(parent))?;
    let viewport = affine
        .bounds(tree.scroll_viewport_rect(viewport_node)?)
        .translated([origin.x, origin.y]);
    let cross = AXES[1 - axis_index(axis)];
    let [start, extent] = segment(viewport, cross);
    let style = tree.style(bar)?;
    let length = authored_axis_length(&style, cross);
    let measured = tree.bounds(bar).map_or(0.0, |rect| segment(rect, cross)[1]);
    let thickness = match length {
        Length::Px(_) | Length::Percent(_) => resolve_length(length, extent),
        _ => measured,
    }
    .clamp(0.0, extent.max(0.0));
    let side = if axis == Orientation::Vertical && is_rtl(tree, viewport_node) {
        start
    } else {
        start + extent - thickness
    };
    Some(with_segment(viewport, cross, side, thickness))
}

fn place_thumb(
    tree: &mut UiTree,
    thumb: NodeId,
    axis: Orientation,
    track: Rect,
    fraction: f64,
    visible: Option<(f64, f64)>,
) -> Option<f32> {
    let [start, extent] = segment(track, axis);
    let mut rect = tree.bounds(thumb)?;
    let length = visible.map_or_else(
        || segment(rect, axis)[1],
        |(visible, minimum)| {
            (f64::from(extent) * visible)
                .max(minimum)
                .min(f64::from(extent)) as f32
        },
    );
    let cross = AXES[1 - axis_index(axis)];
    let [cross_start, cross_extent] = segment(track, cross);
    let mut width = segment(rect, cross)[1];
    if width <= 0.0
        && let Some(style) = tree.style(thumb)
    {
        let authored = authored_axis_length(&style, cross);
        width = match authored {
            Length::Px(_) | Length::Percent(_) => resolve_length(authored, cross_extent),
            _ => cross_extent,
        };
    }
    rect = with_segment(
        rect,
        cross,
        cross_start + (cross_extent - width) * 0.5,
        width,
    );
    let start = start + (extent - length).max(0.0) * fraction as f32;
    set_bounds(tree, thumb, with_segment(rect, axis, start, length));
    Some(start + length * 0.5)
}

fn authored_axis_length(style: &fret_core::NodeStyle, axis: Orientation) -> Length {
    let (slot, length) = match axis {
        Orientation::Horizontal => (style.w, style.width),
        Orientation::Vertical => (style.h, style.height),
    };
    match slot {
        Some(AxisSizing::Fixed(length) | AxisSizing::Length(length)) => length,
        Some(AxisSizing::Percent(percent)) => Length::Percent(percent),
        Some(_) => Length::Auto,
        None => length,
    }
}

fn place_fill(
    tree: &mut UiTree,
    fill: NodeId,
    axis: Orientation,
    track: Rect,
    [first, last]: [f32; 2],
) {
    let start = first.min(last);
    let extent = (last - first).abs();
    set_bounds(tree, fill, with_segment(track, axis, start, extent));
}

fn set_bounds(tree: &mut UiTree, node: NodeId, rect: Rect) {
    let _ = tree
        .node_mut(node)
        .and_then(|mut node| node.set_bounds(rect));
}

impl BaseRuntime {
    pub(super) fn sync_range_parts(&mut self, tree: &UiTree, id: ControlId) {
        let control = &mut self.controls[id];
        let Behavior::Range(range) = &mut control.behavior else {
            return;
        };
        if let Model::Slider(slider) = &mut range.model {
            slider.thumbs.clear();
            slider.thumbs.extend(
                control
                    .parts
                    .iter()
                    .filter(|binding| binding.owner.part == THUMB)
                    .map(|binding| binding.node),
            );
            slider
                .thumbs
                .sort_by_cached_key(|&node| authored_order(tree, control.root, node));
        }
    }

    pub(super) fn sync_range(&mut self, tree: &mut UiTree, id: ControlId) {
        if let Some(control) = self.controls.get(id)
            && let Behavior::Range(range) = &control.behavior
            && let Some(drag) = range.drag
            && (!drag.lease.is_live(tree)
                || (drag.viewport.is_some()
                    || range.target(control, drag.target()).is_none_or(|target| {
                        target.axis != drag.axis || range.track(control, target) != Some(drag.track)
                    }))
                    && self
                        .captured_range_target(tree, drag.lease.contact)
                        .is_none())
        {
            self.cancel_edit(tree, id, false, fret_core::ChangeReason::CaptureLost);
        }
        let control = &mut self.controls[id];
        let Behavior::Range(range) = &mut control.behavior else {
            return;
        };
        if let Model::Split(split) = &mut range.model
            && let Some(ratio) = scalar(&control.value_state.accepted)
        {
            split.observe(control.value_state.generation, ratio, range.step);
        }
        let value = control.value_state.controlled_value();
        let value = value.draft.unwrap_or(value.accepted);
        range.sync(tree, control.root, &control.parts, value);
        if range
            .overlay
            .as_ref()
            .is_some_and(|overlay| overlay.fading(tree.reduced_motion()))
        {
            if self.timed.insert(tree, id, control.root) {
                tree.request_anim_frame(control.root);
            } else if let Some(overlay) = &mut range.overlay {
                overlay.idle.fill(SCROLL_HIDDEN);
                range.sync(tree, control.root, &control.parts, value);
            }
        } else {
            self.timed.remove(&id);
        }
    }

    pub(super) fn advance_range(&mut self, tree: &mut UiTree, id: ControlId, elapsed: Duration) {
        if let Behavior::Range(range) = &mut self.controls[id].behavior
            && let Some(overlay) = &mut range.overlay
        {
            for idle in &mut overlay.idle {
                *idle = idle.saturating_add(elapsed).min(SCROLL_HIDDEN);
            }
            self.project(tree, id);
        }
    }

    /// Synchronizes the range parts after the presenter lays out or scrolls the surface.
    pub fn sync_range_layout(&mut self, tree: &mut UiTree) {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return;
        }
        let mut ranges: SmallVec<[_; 8]> = self.ranges.iter().copied().collect();
        ranges.sort_unstable();
        tree.with_layout_feedback(|tree| {
            for id in ranges {
                let control = &mut self.controls[id];
                let root = control.root;
                let handle = control.part(HANDLE);
                if let Behavior::Range(range) = &mut control.behavior
                    && let Model::Split(split) = &mut range.model
                {
                    // Before the first layout, Core's bounds contain default zero rectangles.
                    let extent = tree
                        .content_bounds(root)
                        .zip(handle.and_then(|handle| tree.bounds(handle)))
                        .map(|(container, handle)| {
                            let extent = segment(container, range.axis)[1];
                            let gap = tree
                                .style(root)
                                .map_or(0.0, |style| resolve_length(style.gap, extent));
                            f64::from(
                                (extent - segment(handle, range.axis)[1] - 2.0 * gap).max(0.0),
                            )
                        });
                    let backwards = horizontal_reversed(range.axis, is_rtl(tree, root));
                    if split.extent == extent && split.backwards == backwards {
                        continue;
                    }
                    split.extent = extent;
                }
                self.project(tree, id);
            }
        });
    }

    pub(super) fn route_range(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let device = input.pointer_device;
        let consumed = match *input.event {
            InputEvent::PointerDown {
                id,
                point,
                button: PointerButton::Primary,
            } => self.begin_range_drag(input, (device, id), point),
            InputEvent::PointerMove { id, point, .. }
                if self.range_drags.contains_key(&(device, id)) =>
            {
                let contact = (device, id);
                if self.captured_range_target(input.tree, contact).is_some() {
                    self.move_range_drag(input, contact, point);
                } else {
                    self.finish_range_drag(input, contact, false);
                }
                true
            }
            InputEvent::PointerUp {
                id,
                point,
                button: PointerButton::Primary,
            } if self.range_drags.contains_key(&(device, id)) => {
                self.release_range_drag(input, (device, id), point)
            }
            InputEvent::PointerCancel { id } if self.range_drags.contains_key(&(device, id)) => {
                self.finish_range_drag(input, (device, id), false);
                true
            }
            InputEvent::DoubleTap { .. } => self.reset_split(input),
            InputEvent::Wheel { .. }
            | InputEvent::TrackpadScroll { .. }
            | InputEvent::PointerMove { .. } => {
                self.sync_routed_scrollbars(input);
                false
            }
            _ if !input.composing => self.route_range_key(input),
            _ => false,
        };
        self.cleanup_range_drags(input);
        consumed
    }

    pub(super) fn cleanup_range_drags(&mut self, input: &mut RoutedInput<'_>) {
        let interrupted: SmallVec<[_; 2]> = self
            .range_drags
            .keys()
            .copied()
            .filter(|&pointer| self.captured_range_target(input.tree, pointer).is_none())
            .collect();
        for pointer in interrupted {
            self.finish_range_drag(input, pointer, false);
        }
    }

    fn sync_routed_scrollbars(&mut self, input: &mut RoutedInput<'_>) {
        let moving = matches!(input.event, InputEvent::PointerMove { .. });
        let mut ancestor = input.target;
        while let Some(node) = ancestor {
            if let Some(id) = self.control(node)
                && let Behavior::Range(range) = &self.controls[id].behavior
                && if moving {
                    range.overlay.is_some()
                } else {
                    self.controls[id].part(VIEWPORT).is_some()
                }
            {
                self.project(input.tree, id);
            }
            ancestor = input.tree.parent(node);
        }
    }

    fn range_press(
        &self,
        tree: &UiTree,
        store: &DataStore,
        (surface, seat): (NodeId, SeatId),
        raw_hit: NodeId,
        pointer: PointerId,
        point: [f32; 2],
    ) -> Option<(ControlId, RangePress)> {
        let (id, hit) = self.target(tree, raw_hit)?;
        let control = &self.controls[id];
        let Behavior::Range(range) = &control.behavior else {
            return None;
        };
        if range.drag.is_some()
            || control.draft.is_some() && !self.can_replace_rejected_draft(id, seat)
            || !control.writable()
            || control.port.is_secret(store)
        {
            return None;
        }
        let target = range.pick(tree, control, hit, point, (surface, seat))?;
        let numeric = range.numeric(target, &control.accepted)?;
        if numeric.min >= numeric.max
            || !tree.can_interact_for_seat(surface, seat, target.node, Interaction::Edit)
        {
            return None;
        }
        let geometry = range.geometry(tree, control, target)?;
        let coordinate = geometry.coordinate(tree, target.axis, point)?;
        let split = matches!(range.model, Model::Split(_));
        let slider_touch =
            matches!(range.model, Model::Slider(_)) && matches!(pointer, PointerId::Touch(_));
        let grab = if split {
            coordinate
        } else if hit == target.node {
            let fraction = if let Model::Slider(slider) = &range.model {
                let fraction = slider.domain.fraction(numeric.value);
                if range.reversed(tree, geometry.node) {
                    1.0 - fraction
                } else {
                    fraction
                }
            } else {
                (numeric.value - numeric.min) / (numeric.max - numeric.min)
            };
            coordinate - geometry.start - geometry.travel * fraction
        } else {
            0.0
        };
        let slop = tree.gesture_slop(pointer);
        let spec = if slider_touch {
            let axis = match target.axis {
                Orientation::Horizontal => DragAxis::Horizontal,
                Orientation::Vertical => DragAxis::Vertical,
            };
            GestureSpec::AxisDrag { axis, slop }
        } else {
            GestureSpec::FreeDrag { slop }
        };
        Some((
            id,
            RangePress {
                hit: tree.occupant_id(raw_hit)?,
                target,
                track: geometry.node,
                base: numeric.value,
                grab,
                viewport: control
                    .part(VIEWPORT)
                    .map(|node| (node, tree.semantics_id(node))),
                spec,
                immediate: !split && !slider_touch,
                track_tap: slider_touch && hit != target.node,
            },
        ))
    }

    pub(super) fn collect_slider_gesture(
        &mut self,
        collect: &mut GestureCollector<'_>,
        store: &DataStore,
    ) {
        let tree = collect.tree();
        let gesture = collect.gesture();
        let Some(sequence) = tree.gesture_arena().sequence(gesture).copied() else {
            return;
        };
        let pointer = sequence.key.pointer;
        let contact = (sequence.key.device, pointer);
        if self.range_drags.contains_key(&contact) {
            return;
        }
        let Some((id, press)) = self.range_press(
            tree,
            store,
            (sequence.surface, sequence.seat),
            collect.target(),
            pointer,
            sequence.down,
        ) else {
            return;
        };
        let control = &self.controls[id];
        if !matches!(&control.behavior, Behavior::Range(range) if matches!(range.model, Model::Slider(_)))
        {
            return;
        }
        let event = InputEvent::PointerDown {
            id: pointer,
            button: sequence.key.button,
            point: sequence.down,
        };
        let route = PointerRoute {
            surface: sequence.surface,
            seat: sequence.seat,
            device: sequence.key.device,
            event: &event,
            target: Some(press.hit.node),
            capture_token_before: None,
            gesture_before: None,
            composing: false,
            cleanup_only: false,
        };
        let target = press.target.node;
        let Some(lease) = PointerLease::new(tree, route, target)
            .filter(|lease| lease.has_capture_at(tree, press.hit))
        else {
            return;
        };
        let depth = std::iter::successors(Some(target), |&node| tree.parent(node))
            .take_while(|&node| node != sequence.surface)
            .count()
            + 1;
        let Ok(candidate) = collect.register(GestureRegistration {
            owner: OwnerStamp {
                node: target,
                occupant: lease.owner.epoch,
                registration_gen: control.generation,
            },
            spec: press.spec,
            depth,
            immediate: press.immediate,
            strict_tap: false,
        }) else {
            return;
        };
        self.store_range_drag(id, press.drag(lease, sequence.down, candidate));
    }

    fn store_range_drag(&mut self, id: ControlId, drag: Drag) {
        if let Behavior::Range(range) = &mut self.controls[id].behavior {
            range.drag = Some(drag);
            self.range_drags.insert(drag.lease.contact, id);
        }
    }

    fn begin_range_drag(
        &mut self,
        input: &mut RoutedInput<'_>,
        contact: PointerContact,
        point: [f32; 2],
    ) -> bool {
        let (device, pointer) = contact;
        let Some(hit) = input.target else {
            return false;
        };
        let Some(capture) = input
            .tree
            .pointer_capture_for_device(device, pointer)
            .filter(|capture| capture.target == hit)
        else {
            return false;
        };
        let (id, mut drag) = if let Some(drag) = self.range_drag(contact) {
            if drag.capture_owner().node != capture.target
                || !drag.lease.matches_input(input.pointer_route())
                || self.captured_range_target(input.tree, contact).is_none()
            {
                return false;
            }
            (self.range_drags[&contact], drag)
        } else {
            let Some((id, press)) = self.range_press(
                input.tree,
                input.store,
                (input.surface, input.seat),
                hit,
                pointer,
                point,
            ) else {
                return false;
            };
            let control = &self.controls[id];
            let Behavior::Range(range) = &control.behavior else {
                return false;
            };
            match &range.model {
                Model::Slider(_) => return false,
                Model::Split(split)
                    if input.tree.pointer_press_count_for_device(device, pointer) == Some(2) =>
                {
                    return range
                        .adjust(control, press.target, split.reset)
                        .is_some_and(|(next, value)| {
                            self.edit_range(input, id, press.target, next, value, pointer.source())
                                .is_some()
                        });
                }
                _ => {}
            }
            let Some(lease) =
                PointerLease::new(input.tree, input.pointer_route(), press.target.node)
                    .filter(|lease| lease.has_capture_at(input.tree, press.hit))
            else {
                return false;
            };
            let Some(gesture) = lease.gesture else {
                return false;
            };
            let Ok(candidate) = self.register_control_gesture(
                input.tree,
                gesture,
                id,
                press.target.node,
                press.spec,
                press.immediate,
            ) else {
                return false;
            };
            (id, press.drag(lease, point, candidate))
        };
        let immediate =
            drag.lease.candidate_state(input.tree, drag.candidate) == Some(CandidateState::Claimed);
        if immediate && !self.claim_range_edit(input, id, &mut drag) {
            let _ = self.take_range_drag(input.tree, id);
            return false;
        }
        self.store_range_drag(id, drag);
        if !immediate && matches!(pointer, PointerId::Touch(_)) {
            return true;
        }
        if drag.viewport.is_none() || pointer != PointerId::Mouse {
            let _ = input
                .tree
                .set_focus_for_seat(input.surface, drag.lease.seat(), drag.target());
        }
        if immediate
            && self
                .target(input.tree, hit)
                .is_some_and(|(_, node)| node != drag.target())
        {
            self.preview_range_drag(input, id, point, true);
        } else {
            self.project(input.tree, id);
        }
        true
    }

    fn claim_range_edit(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        drag: &mut Drag,
    ) -> bool {
        let captured = drag.lease.claim_with_options(
            input.tree,
            Some(drag.candidate),
            false,
            true,
            PointerLockCursor::Hidden,
        );
        if captured {
            let started = if let Some((viewport, _)) = drag.viewport {
                drag.scroll_lease = input.tree.acquire_scroll_write_lease(
                    input.surface,
                    viewport,
                    axis_index(drag.axis) as u8,
                );
                drag.scroll_lease.is_some()
            } else {
                if self.can_replace_rejected_draft(id, drag.lease.seat()) {
                    if let Behavior::Range(range) = &mut self.controls[id].behavior {
                        range.drag = None;
                    }
                    self.range_drags.remove(&drag.lease.contact);
                    self.cancel_edit(input.tree, id, false, ChangeReason::Drag);
                }
                self.handle_with_reason(
                    input.tree,
                    input.store,
                    input.surface,
                    ControlInput {
                        target: drag.target(),
                        source: drag.lease.pointer().source(),
                        seat: drag.lease.seat(),
                        event: ControlEvent::Begin,
                    },
                    ChangeReason::Drag,
                )
                .is_some()
            };
            if started {
                drag.capture = RangeCapture::Editing;
                return true;
            }
        }
        drag.retire(input.tree);
        false
    }

    fn release_range_drag(
        &mut self,
        input: &mut RoutedInput<'_>,
        contact: PointerContact,
        point: [f32; 2],
    ) -> bool {
        let release = self.range_drag(contact).filter(|&drag| {
            drag.lease.is_live(input.tree)
                && drag.capture_owner().is_live_in(input.tree)
                && self.valid_range_drag(input.tree, self.range_drags[&contact], drag)
                && drag.lease.accepts_release(
                    input.pointer_route(),
                    input.capture_before,
                    drag.capture_owner().node,
                )
                && match drag.capture {
                    RangeCapture::Editing => drag.lease.ended_as_winner(input.tree, drag.candidate),
                    RangeCapture::Pending { .. } => drag
                        .lease
                        .gesture
                        .and_then(|gesture| input.tree.gesture_arena().sequence(gesture))
                        .is_some_and(|sequence| sequence.phase == SequencePhase::Ended),
                }
        });
        let mut submit = release.is_some();
        if let Some(drag) = release {
            match drag.capture {
                RangeCapture::Pending {
                    track_tap: true, ..
                } => {
                    return self.finish_slider_touch_tap(input, drag, point);
                }
                RangeCapture::Pending { .. } => {}
                RangeCapture::Editing if point != drag.point || drag.slider_revalidate => {
                    let previewed =
                        self.preview_range_drag(input, self.range_drags[&contact], point, false);
                    submit = previewed || !drag.slider_revalidate;
                }
                RangeCapture::Editing => {}
            }
        }
        self.finish_range_drag(input, contact, submit);
        true
    }

    fn finish_slider_touch_tap(
        &mut self,
        input: &mut RoutedInput<'_>,
        mut drag: Drag,
        point: [f32; 2],
    ) -> bool {
        let id = self.range_drags[&drag.lease.contact];
        let _ = self.take_range_drag(input.tree, id);
        if drag
            .lease
            .gesture
            .and_then(|gesture| input.tree.gesture_arena().winner_registration(gesture))
            .is_none_or(|winner| winner.spec != GestureSpec::Tap)
        {
            return false;
        }
        let control = &self.controls[id];
        let Behavior::Range(range) = &control.behavior else {
            return false;
        };
        let Some((next, value)) = range.pointer_value(input.tree, control, &mut drag, point, false)
        else {
            return false;
        };
        let target = Target {
            node: drag.target(),
            axis: drag.axis,
        };
        let seat = drag.lease.seat();
        if next != drag.target()
            && !input
                .tree
                .can_interact_for_seat(input.surface, seat, next, Interaction::Edit)
        {
            return false;
        }
        if self.can_replace_rejected_draft(id, seat) {
            self.cancel_edit(input.tree, id, false, ChangeReason::Drag);
        }
        let _ = input
            .tree
            .set_focus_for_seat(input.surface, seat, drag.target());
        self.commit_range(
            input.tree,
            input.store,
            input.surface,
            id,
            target,
            next,
            seat,
            drag.lease.pointer().source(),
            value,
            ChangeReason::Programmatic,
        )
        .is_some()
    }

    fn range_drag(&self, contact: PointerContact) -> Option<Drag> {
        let id = *self.range_drags.get(&contact)?;
        let Behavior::Range(range) = &self.controls.get(id)?.behavior else {
            return None;
        };
        range.drag.filter(|drag| drag.lease.contact == contact)
    }

    pub(super) fn captured_range_target(
        &self,
        tree: &UiTree,
        contact: PointerContact,
    ) -> Option<NodeId> {
        let drag = self.range_drag(contact)?;
        (drag.lease.is_live(tree)
            && drag.lease.has_capture_at(tree, drag.capture_owner())
            && matches!(
                drag.lease.candidate_state(tree, drag.candidate),
                Some(CandidateState::Pending | CandidateState::Claimed)
            )
            && self.valid_range_drag(tree, self.range_drags[&contact], drag))
        .then_some(drag.target())
    }

    fn valid_range_drag(&self, tree: &UiTree, id: ControlId, drag: Drag) -> bool {
        let control = &self.controls[id];
        let Behavior::Range(range) = &control.behavior else {
            return false;
        };
        !matches!(&range.model, Model::Slider(slider) if slider.domain.min == slider.domain.max)
            && range.target(control, drag.target()).is_some_and(|target| {
                target.axis == drag.axis && range.track(control, target) == Some(drag.track)
            })
            && control
                .part(VIEWPORT)
                .map(|node| (node, tree.semantics_id(node)))
                == drag.viewport
            && drag.viewport.is_none_or(|(node, _)| {
                tree.kind(node).is_some() && tree.scroll_limit(node)[axis_index(drag.axis)] != 0.0
            })
            && drag
                .scroll_lease
                .is_none_or(|lease| tree.scroll_write_lease(lease.node, lease.axis) == Some(lease))
    }

    fn move_range_drag(
        &mut self,
        input: &mut RoutedInput<'_>,
        contact: PointerContact,
        point: [f32; 2],
    ) {
        let Some(mut drag) = self
            .range_drag(contact)
            .filter(|drag| drag.point != point && drag.lease.matches_input(input.pointer_route()))
        else {
            return;
        };
        let id = self.range_drags[&contact];
        if matches!(drag.capture, RangeCapture::Pending { .. }) {
            if drag.lease.candidate_state(input.tree, drag.candidate)
                != Some(CandidateState::Claimed)
            {
                return;
            }
            if !self.claim_range_edit(input, id, &mut drag) {
                self.finish_range_drag(input, contact, false);
                return;
            }
            self.store_range_drag(id, drag);
            let _ = input
                .tree
                .set_focus_for_seat(input.surface, drag.lease.seat(), drag.target());
        }
        self.preview_range_drag(input, id, point, true);
    }

    fn preview_range_drag(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        point: [f32; 2],
        captured: bool,
    ) -> bool {
        let control = &self.controls[id];
        let Behavior::Range(range) = &control.behavior else {
            return false;
        };
        let Some(mut drag) = range.drag else {
            return false;
        };
        if !control.writable()
            || control.port.is_secret(input.store)
            || !drag.lease.is_live(input.tree)
        {
            return false;
        }
        let revalidate = drag.slider_revalidate && drag.point == point;
        let Some((next, value)) =
            range.pointer_value(input.tree, control, &mut drag, point, revalidate)
        else {
            return false;
        };
        if next != drag.target() {
            let Some(owner) = input.tree.occupant_id(next) else {
                return false;
            };
            let eligible = control
                .draft
                .as_ref()
                .is_none_or(|draft| draft.matches_nodes(input.tree, control.root))
                && input.tree.can_interact_for_seat(
                    input.surface,
                    drag.lease.seat(),
                    next,
                    Interaction::Edit,
                );
            if !eligible
                || captured
                    && !input.tree.transfer_pointer_capture_for_device(
                        drag.lease.device(),
                        drag.lease.pointer(),
                        next,
                    )
            {
                return false;
            }
            if let Some(draft) = self.controls[id].draft.as_mut() {
                draft.target = next;
                draft.target_identity = input.tree.semantics_id(next);
            }
            drag.lease.owner = owner;
            if captured {
                // Core rotates the capture token when a slider hands off to another thumb.
                drag.lease.capture_token = input
                    .tree
                    .controller_capture_token_for_device(drag.lease.device(), drag.lease.pointer());
            }
        }
        if let Some(lease) = drag.scroll_lease {
            if let Some(value) = scalar(&value) {
                input.tree.write_leased_scroll(lease, value as f32);
            }
        } else if self
            .preview_edit(
                input.tree,
                id,
                EditProposal::absolute(value, EditPhase::Live, ChangeReason::Drag),
            )
            .is_none()
        {
            return false;
        }
        if let Behavior::Range(range) = &mut self.controls[id].behavior {
            drag.point = point;
            range.drag = Some(drag);
        }
        self.project(input.tree, id);
        true
    }

    fn finish_range_drag(
        &mut self,
        input: &mut RoutedInput<'_>,
        contact: PointerContact,
        submit: bool,
    ) {
        let Some(&id) = self.range_drags.get(&contact) else {
            return;
        };
        if !submit || self.controls[id].port.is_secret(input.store) {
            self.cancel_range_drag(input.tree, id);
            let reason = if matches!(input.event, InputEvent::Cancel { .. })
                || matches!(input.event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Escape && !stroke.modifiers.shortcut())
            {
                fret_core::ChangeReason::Escape
            } else {
                fret_core::ChangeReason::CaptureLost
            };
            self.cancel_edit(input.tree, id, false, reason);
        } else {
            if let Some(drag) = self.take_range_drag(input.tree, id) {
                if let Some(lease) = drag.scroll_lease {
                    input.tree.release_scroll_write_lease(lease);
                }
                if let (Some(draft), Some(value)) = (
                    self.controls[id].draft.as_ref(),
                    self.controls[id].draft_value(),
                ) {
                    self.defer_slider_focus(
                        input.tree,
                        draft.key,
                        input.surface,
                        drag.original_target,
                        drag.target(),
                        value.clone(),
                    );
                }
            }
            if self.controls[id].draft.is_some()
                && self.submit(input.tree, input.store, id).is_none()
            {
                self.cancel(input.tree, id, false);
            }
        }
        self.project(input.tree, id);
    }

    fn take_range_drag(&mut self, tree: &mut UiTree, id: ControlId) -> Option<Drag> {
        let Behavior::Range(range) = &mut self.controls.get_mut(id)?.behavior else {
            return None;
        };
        let drag = range.drag.take()?;
        self.range_drags.remove(&drag.lease.contact);
        drag.retire(tree);
        Some(drag)
    }

    pub(super) fn cancel_range_drag(&mut self, tree: &mut UiTree, id: ControlId) {
        let Some(drag) = self.take_range_drag(tree, id) else {
            return;
        };
        if let Some(lease) = drag.scroll_lease {
            if self.valid_range_drag(tree, id, drag) {
                tree.write_leased_scroll(lease, drag.base as f32);
            }
            tree.release_scroll_write_lease(lease);
        }
    }

    fn edit_range(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        target: Target,
        next: NodeId,
        value: UiValue,
        source: ChangeSource,
    ) -> Option<EditKey> {
        self.commit_range(
            input.tree,
            input.store,
            input.surface,
            id,
            target,
            next,
            input.seat,
            source,
            value,
            match input.event {
                InputEvent::Wheel { .. } | InputEvent::TrackpadScroll { .. } => {
                    fret_core::ChangeReason::Wheel
                }
                InputEvent::KeyDown { .. } | InputEvent::Navigate { .. } => {
                    fret_core::ChangeReason::StepKey
                }
                _ => fret_core::ChangeReason::Programmatic,
            },
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Range commits may change the focus target while keeping the original axis"
    )]
    fn commit_range(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: Target,
        next: NodeId,
        seat: SeatId,
        source: ChangeSource,
        value: UiValue,
        reason: fret_core::ChangeReason,
    ) -> Option<EditKey> {
        let control = self.controls.get(id)?;
        let Behavior::Range(range) = &control.behavior else {
            return None;
        };
        if range.drag.is_some()
            || !tree.can_interact_for_seat(surface, seat, target.node, Interaction::Edit)
            || !tree.can_interact_for_seat(surface, seat, next, Interaction::Edit)
        {
            return None;
        }
        if let Some(viewport) = control.part(VIEWPORT) {
            let value = scalar(&value)?;
            let lease =
                tree.acquire_scroll_write_lease(surface, viewport, axis_index(target.axis) as u8)?;
            let applied = tree.write_leased_scroll(lease, value as f32);
            tree.release_scroll_write_lease(lease);
            let key = EditKey {
                control: id,
                generation: control.generation,
                seat,
                tx: TransactionId::allocate().0,
            };
            self.project(tree, id);
            return applied.then_some(key);
        }
        if !control.writable() || control.port.is_secret(store) || !control.accepts_edit(&value) {
            return None;
        }
        let key = self.begin_edit(
            tree,
            id,
            EditOrigin {
                target: next,
                surface,
                source,
                seat,
            },
            reason,
        )?;
        self.defer_slider_focus(tree, key, surface, target.node, next, value.clone());
        let submitted = self
            .preview_edit(
                tree,
                id,
                EditProposal::absolute(value, EditPhase::Commit, reason),
            )
            .and_then(|_| self.submit(tree, store, id));
        if submitted.is_none() {
            self.settle_range_focus(tree, key, SettlementOutcome::Retired);
            self.cancel_edit(tree, id, false, reason);
            self.project(tree, id);
        }
        submitted
    }

    fn route_range_key(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let (Some(node), Some(key)) = (input.tree.input_control_key(), input.key()) else {
            return false;
        };
        let Some((id, _)) = self.target(input.tree, node) else {
            return false;
        };
        let control = &self.controls[id];
        let Behavior::Range(range) = &control.behavior else {
            return false;
        };
        let Some(target) = range.target(control, node) else {
            return false;
        };
        let shift =
            matches!(input.event, InputEvent::KeyDown { stroke, .. } if stroke.modifiers.shift);
        if matches!(key, KeyCode::Enter | KeyCode::NumpadEnter)
            && matches!(input.event, InputEvent::KeyDown { repeat: true, .. })
        {
            return false;
        }
        let Some((next, value)) = range.key_value(input.tree, control, target, &key, shift) else {
            return false;
        };
        self.edit_range(input, id, target, next, value, input.source())
            .is_some()
    }

    fn defer_slider_focus(
        &mut self,
        tree: &UiTree,
        key: EditKey,
        surface: NodeId,
        original: NodeId,
        proposed: NodeId,
        proposal: UiValue,
    ) {
        if original != proposed
            && tree.focused_for_seat(key.seat) == Some(original)
            && let Some(original) = tree.occupant_id(original)
            && let Behavior::Range(range) = &mut self.controls[key.control].behavior
            && let Model::Slider(slider) = &mut range.model
        {
            slider.pending_focus = Some(SwapFocus {
                key,
                surface,
                original,
                focus_revision: tree.focus_revision_for_seat(key.seat),
                proposed,
                proposal,
            });
        }
    }

    pub(super) fn settle_range_focus(
        &mut self,
        tree: &mut UiTree,
        key: EditKey,
        outcome: SettlementOutcome,
    ) {
        let Some(control) = self.controls.get_mut(key.control) else {
            return;
        };
        if let Behavior::Range(range) = &mut control.behavior
            && let Model::Slider(slider) = &mut range.model
            && let Some(focus) = slider.pending_focus.take_if(|focus| focus.key == key)
            && matches!(outcome, SettlementOutcome::Applied { .. })
            && control.value_state.generation == key.generation
            && focus.original.is_live_in(tree)
            && tree.focus_revision_for_seat(key.seat) == focus.focus_revision
            && tree.focused_for_seat(key.seat) == Some(focus.original.node)
            && let Some(next) = slider.canonical_thumb(&focus, &control.value_state.accepted)
            && tree.can_interact_for_seat(focus.surface, key.seat, next, Interaction::Edit)
        {
            let _ = tree.set_focus_for_seat(focus.surface, key.seat, next);
        }
    }

    fn reset_split(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let Some((id, node)) = input.target.and_then(|node| self.target(input.tree, node)) else {
            return false;
        };
        let control = &self.controls[id];
        let Behavior::Range(range) = &control.behavior else {
            return false;
        };
        let Model::Split(split) = &range.model else {
            return false;
        };
        let Some(target) = range.target(control, node) else {
            return false;
        };
        let Some((next, value)) = range.adjust(control, target, split.reset) else {
            return false;
        };
        self.edit_range(input, id, target, next, value, input.source())
            .is_some()
    }

    pub(super) fn semantic_range(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        seat: SeatId,
        request: SemanticActionRequest,
    ) -> Option<EditKey> {
        if !self.owns(tree, store) {
            return None;
        }
        let (id, _) = self.target(tree, request.target)?;
        self.sync_range(tree, id);
        let control = &self.controls[id];
        let Behavior::Range(range) = &control.behavior else {
            return None;
        };
        let target = range.target(control, request.target)?;
        let (next, value) = range.semantic(control, target.node, request)?;
        self.commit_range(
            tree,
            store,
            surface,
            id,
            target,
            next,
            seat,
            ChangeSource::Programmatic,
            value,
            fret_core::ChangeReason::Programmatic,
        )
    }
}

fn axis_index(axis: Orientation) -> usize {
    usize::from(axis == Orientation::Vertical)
}

fn segment(rect: Rect, axis: Orientation) -> [f32; 2] {
    match axis {
        Orientation::Horizontal => [rect.x, rect.width],
        Orientation::Vertical => [rect.y, rect.height],
    }
}

fn with_segment(rect: Rect, axis: Orientation, origin: f32, length: f32) -> Rect {
    match axis {
        Orientation::Horizontal => Rect::new(origin, rect.y, length, rect.height),
        Orientation::Vertical => Rect::new(rect.x, origin, rect.width, length),
    }
}
