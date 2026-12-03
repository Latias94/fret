use std::time::Duration;

use fret_core::{
    ChangeReason, EditPhase, FocusMode, NodeId, PointerFilter, PointerId, PseudoState, SeatId,
    UiTree,
    behaviors::{FocusScope, Interaction, KeepLifecycle, LogicalFocusRow},
    input::{ControlKeys, KeyCode},
    layout::{Length, Position},
    semantics::{Orientation, SemanticsRole as Role},
};
use fret_data::{
    DataStore, SandboxTags, UiValue,
    patch::MountedBlueprint,
    schema::{PropSpec, PropType},
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlReadView, ControlSpec,
    ControlState, EditKey, EditProposal, EffectOp, PartBinding, PartCardinality as Count, PortKind,
    StepOutput,
    projector::{Projection, activatable, activation},
    registry::{
        CLOSE, INDICATOR, PANEL, STRIP, TAB, action_port, project, schema_parts, value_ports,
    },
};

const VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::String);
pub(crate) const DIRTY_INDICATOR: crate::PartId = crate::PartId("dirty-indicator");
const PARTS: [ControlPartSpec; 6] = [
    ControlPartSpec::new(STRIP.0, Count::ZeroOrOne),
    ControlPartSpec::new(TAB.0, Count::OneOrMore),
    ControlPartSpec::new(PANEL.0, Count::ZeroOrMore),
    ControlPartSpec::new(CLOSE.0, Count::ZeroOrMore),
    ControlPartSpec::new(DIRTY_INDICATOR.0, Count::ZeroOrMore),
    ControlPartSpec::new(INDICATOR.0, Count::ZeroOrOne),
];
const ORIENTED: &[&str] = &["data-orientation", "data-invalid", "data-disabled"];
const SELECTION: &[&str] = &[
    "data-state",
    "data-active",
    "data-invalid",
    "data-disabled",
    "data-orientation",
    "data-activation",
];
const CLOSE_STATE: &[&str] = &[
    "data-state",
    "data-invalid",
    "data-disabled",
    "data-closable",
    "data-dirty",
];
const PRESENTATION: [crate::ProjectionSpec; 7] = [
    project(None, Role::Tabs, PseudoState::INVALID, ORIENTED),
    project(Some(STRIP), Role::Tabs, PseudoState::INVALID, ORIENTED),
    project(
        Some(TAB),
        Role::Tab,
        PseudoState::SELECTED.union(PseudoState::INVALID),
        SELECTION,
    ),
    project(Some(PANEL), Role::TabPanel, PseudoState::INVALID, SELECTION),
    project(
        Some(DIRTY_INDICATOR),
        Role::Box,
        PseudoState::empty(),
        CLOSE_STATE,
    ),
    project(Some(CLOSE), Role::Button, PseudoState::empty(), CLOSE_STATE),
    project(Some(INDICATOR), Role::Box, PseudoState::empty(), ORIENTED),
];
const STRIP_SPEC: ControlSpec = ControlSpec {
    projections: &[
        project(None, Role::Group, PseudoState::INVALID, ORIENTED),
        PRESENTATION[1],
        PRESENTATION[2],
        PRESENTATION[3],
        PRESENTATION[4],
        PRESENTATION[5],
    ],
    ..SPEC
};

pub(crate) const SPEC: ControlSpec = ControlSpec {
    tag: "tabs",
    kind: ControlKind::Tabs,
    sandbox_tag: SandboxTags::BOX,
    parts: &PARTS,
    ports: &[
        value_ports(VALUE)[0],
        value_ports(VALUE)[1],
        action_port("close"),
    ],
    schema_parts: &schema_parts(PARTS),
    properties: &[
        VALUE.value_properties()[0],
        VALUE.value_properties()[1],
        PropSpec::new("orientation", PropType::Enum(&["horizontal", "vertical"])),
        PropSpec::new("activation", PropType::Enum(&["automatic", "manual"])),
        PropSpec::new(
            "selection-fallback",
            PropType::Enum(&["adjacent", "recent"]),
        ),
        PropSpec::new("dirty", PropType::Bool),
        PropSpec::new(
            "keep-lifecycle",
            PropType::Enum(&["keep", "release", "destroy"]),
        ),
        PropSpec::new(
            "indicator-space",
            PropType::Enum(&["layout", "transformed"]),
        ),
        PropSpec::new("indicator-duration", PropType::Scalar),
    ],
    projections: &PRESENTATION,
    focus_owner: Some(TAB),
    active_descendant_target: None,
    keyed_parts: &[TAB, PANEL, CLOSE, DIRTY_INDICATOR],
    visual_outputs: ORIENTED,
    parked_input_keepalive: true,
};

#[derive(Debug)]
pub(crate) struct Tabs {
    pub tabs: SmallVec<[Tab; 4]>,
    pub previous_order: SmallVec<[Tab; 4]>,
    pub recent_fallback: bool,
    pub fallback_request: Option<FallbackRequest>,
    pub press_keys: FxHashMap<PointerId, (NodeId, NodeId, SmolStr)>,
    duplicate_parts: SmallVec<[PartBinding; 2]>,
    pub orientation: Orientation,
    pub automatic: bool,
    pub roving: Option<NodeId>,
    pub selected: Option<SmolStr>,
    pub recent: SmallVec<[SmolStr; 4]>,
    pub lifecycle: KeepLifecycle,
    pub indicator: Indicator,
}

#[derive(Debug)]
pub(crate) struct FallbackRequest {
    pub stale: SmolStr,
    pub order: SmallVec<[SmolStr; 4]>,
    pub requested: Option<(fret_data::UiValue, EditKey)>,
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            tabs: SmallVec::new(),
            previous_order: SmallVec::new(),
            recent_fallback: false,
            fallback_request: None,
            press_keys: FxHashMap::default(),
            duplicate_parts: SmallVec::new(),
            orientation: Orientation::Horizontal,
            automatic: true,
            roving: None,
            selected: None,
            recent: SmallVec::new(),
            lifecycle: KeepLifecycle::Keep,
            indicator: Indicator::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tab {
    pub key: SmolStr,
    pub header: NodeId,
    pub panel: Option<NodeId>,
    pub close: Option<NodeId>,
    pub closable: bool,
    pub dirty: bool,
}

impl Tab {
    pub fn owns_focus(&self, tree: &UiTree, node: NodeId) -> bool {
        std::iter::successors(Some(node), |&node| tree.parent(node))
            .any(|node| node == self.header || Some(node) == self.close || Some(node) == self.panel)
    }
}

fn contains(tree: &UiTree, root: NodeId, node: NodeId) -> bool {
    std::iter::successors(Some(node), |&node| tree.parent(node)).any(|node| node == root)
}

pub(crate) enum Event {
    Activate(NodeId),
    Navigate(NodeId),
}

pub(crate) fn step(
    state: &Tabs,
    event: Event,
    view: ControlReadView<'_>,
) -> StepOutput<Option<NodeId>> {
    let (header, navigate) = match event {
        Event::Activate(header) => (header, false),
        Event::Navigate(header) => (header, true),
    };
    for tab in &state.tabs {
        if tab.header != header {
            continue;
        }
        let mut result = StepOutput::default();
        if navigate {
            result.effects.push(EffectOp::Focus(header));
            result.changes = Some(header);
        }
        if view.writable && !navigate {
            let reason = if navigate {
                ChangeReason::StepKey
            } else {
                ChangeReason::TriggerToggle
            };
            result.proposal = Some(EditProposal::absolute(
                UiValue::from(tab.key.as_str()),
                EditPhase::Commit,
                reason,
            ));
        }
        return result;
    }
    StepOutput::default()
}

impl Tabs {
    pub fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.orientation = if prop("orientation").as_str() == Some("vertical") {
            Orientation::Vertical
        } else {
            Orientation::Horizontal
        };
        self.automatic = prop("activation").as_str() != Some("manual");
        self.recent_fallback = prop("selection-fallback").as_str() == Some("recent");
        self.lifecycle = match prop("keep-lifecycle").as_str() {
            Some("release") => KeepLifecycle::Release,
            Some("destroy") => KeepLifecycle::Destroy,
            _ => KeepLifecycle::Keep,
        };
        self.indicator.transformed = prop("indicator-space").as_str() == Some("transformed");
        self.indicator.duration = crate::runtime::duration_prop(&prop("indicator-duration"), 160);
    }

    pub fn sync_parts(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        mount: &MountedBlueprint,
        store: &DataStore,
        parts: &[PartBinding],
        keys: &FxHashMap<NodeId, SmolStr>,
    ) {
        std::mem::swap(&mut self.tabs, &mut self.previous_order);
        self.tabs.clear();
        self.duplicate_parts.clear();
        let mut seen = FxHashSet::default();
        for part in parts {
            if matches!(part.owner.part, TAB | PANEL | CLOSE)
                && let Some(key) = keys.get(&part.node)
                && !seen.insert((part.owner.part, key))
            {
                self.duplicate_parts.push(*part);
            }
        }
        let unique = |part: &PartBinding| !self.duplicate_parts.contains(part);
        let panels: FxHashMap<_, _> = parts
            .iter()
            .filter(|part| part.owner.part == PANEL && unique(part))
            .filter_map(|part| Some((keys.get(&part.node)?, part.node)))
            .collect();
        self.tabs.extend(
            parts
                .iter()
                .filter(|part| part.owner.part == TAB && unique(part))
                .filter_map(|part| {
                    let key = keys.get(&part.node)?;
                    let close = parts
                        .iter()
                        .find(|close| {
                            close.owner.part == CLOSE
                                && unique(close)
                                && (std::iter::successors(tree.parent(close.node), |&node| {
                                    tree.parent(node)
                                })
                                .take_while(|&node| node != root)
                                .any(|node| node == part.node)
                                    || keys.get(&close.node) == Some(key))
                        })
                        .map(|close| close.node);
                    let closable = match mount.active_prop(store, part.node, "closable") {
                        Some(UiValue::Bool(value)) => value,
                        _ => {
                            close.is_some()
                                || mount
                                    .event_action(root, &fret_core::EventKind::named("close"))
                                    .is_some()
                        }
                    };
                    Some(Tab {
                        key: key.clone(),
                        header: part.node,
                        panel: panels.get(key).copied(),
                        close,
                        closable,
                        dirty: mount.active_prop(store, part.node, "dirty")
                            == Some(UiValue::Bool(true)),
                    })
                }),
        );
        self.tabs
            .sort_by_cached_key(|tab| crate::runtime::authored_order(tree, root, tab.header));
        self.press_keys.retain(|_, (_, header, key)| {
            self.tabs
                .iter()
                .any(|tab| tab.header == *header && tab.key == *key && tab.closable)
        });
    }

    fn control_keys(&self) -> ControlKeys {
        ControlKeys::EDGES
            | ControlKeys::DELETE
            | match self.orientation {
                Orientation::Horizontal => ControlKeys::HORIZONTAL,
                Orientation::Vertical => ControlKeys::VERTICAL,
            }
    }

    pub fn navigate(
        &self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        target: NodeId,
        key: &KeyCode,
    ) -> Option<NodeId> {
        if tree.focused_for_seat(seat) != Some(target) {
            return None;
        }
        crate::runtime::next_roving(
            tree,
            surface,
            seat,
            self.tabs.iter().map(|tab| tab.header),
            Some(target),
            key,
            self.orientation,
        )
    }

    pub fn project(&self, projector: &ControlProjector, tree: &mut UiTree, control: &ControlState) {
        let strip = control.part(STRIP);
        tree.set_control_focus_mode(control.root, Some(FocusMode::Click));
        let spec = if strip.is_some() {
            &STRIP_SPEC
        } else {
            control.spec
        };
        let direction = if self.orientation == Orientation::Vertical {
            "vertical"
        } else {
            "horizontal"
        };
        for (node, part) in
            std::iter::once((control.root, None)).chain(strip.map(|node| (node, Some(STRIP))))
        {
            let mut projection = Projection {
                pseudo: control.projected_state()
                    | if self.duplicate_parts.is_empty() {
                        PseudoState::empty()
                    } else {
                        PseudoState::INVALID
                    },
                ..Default::default()
            };
            if part.is_some() || strip.is_none() {
                projection.semantics.orientation = Some(self.orientation);
            }
            projection.attr("data-orientation", direction);
            projector.project(tree, spec, node, part, projection);
        }

        let accepted = self.selected.as_deref();
        let displayed = control.displayed_value().as_str();
        let selected = self
            .tabs
            .iter()
            .find(|tab| Some(tab.key.as_str()) == accepted);
        let tab_stop = tree
            .focused()
            .or(self.roving)
            .and_then(|node| {
                self.tabs
                    .iter()
                    .find(|tab| tab.header == node && enabled(tree, node))
            })
            .or(selected)
            .or_else(|| self.tabs.iter().find(|tab| enabled(tree, tab.header)));
        let scope = strip.or_else(|| {
            self.tabs
                .first()
                .and_then(|tab| tree.parent(tab.header))
                .filter(|&parent| {
                    self.tabs
                        .iter()
                        .all(|tab| contains(tree, parent, tab.header))
                        && !self
                            .tabs
                            .iter()
                            .filter_map(|tab| tab.panel)
                            .any(|panel| contains(tree, parent, panel))
                })
        });
        if let Some(scope) = scope {
            tree.set_focus_scope(
                scope,
                Some(FocusScope {
                    roving: true,
                    tab_order: self.tabs.iter().map(|tab| tab.header).collect(),
                    last_focused: tab_stop.map(|tab| tab.header),
                    ..Default::default()
                }),
            );
        }
        for part in &self.duplicate_parts {
            projector.clear(tree, part.node);
            tree.set_control_hidden(part.node, true);
        }
        for (index, tab) in self.tabs.iter().enumerate() {
            let active = Some(tab.key.as_str()) == accepted;
            let preview = Some(tab.key.as_str()) == displayed;
            let mut projection = Projection {
                pseudo: control.projected_state(),
                active,
                state: Some(if active {
                    "selected"
                } else if preview {
                    "pending"
                } else {
                    "idle"
                }),
                ..Default::default()
            };
            projection.pseudo.set(PseudoState::SELECTED, active);
            projection.attr("data-orientation", direction);
            projection.attr(
                "data-activation",
                if self.automatic {
                    "automatic"
                } else {
                    "manual"
                },
            );
            projection.semantics.controls.extend(tab.panel);
            projection.semantics.actions = activatable(control.port.writable());
            tree.set_control_hidden(tab.header, false);
            for (node, part) in std::iter::once((tab.header, TAB))
                .chain(tab.close.map(|node| (node, CLOSE)))
                .chain(tab.panel.map(|node| (node, PANEL)))
            {
                tree.set_logical_focus_row(
                    node,
                    control.root,
                    LogicalFocusRow {
                        key: tab.key.clone(),
                        index,
                        parent: Some(part.0.into()),
                    },
                );
            }
            if let Some(close) = tab.close {
                activation(tree, close, FocusMode::Accessibility, ControlKeys::DELETE);
                let mut projection = Projection::default();
                projection.attr("data-closable", if tab.closable { "true" } else { "false" });
                projection.attr("data-dirty", if tab.dirty { "true" } else { "false" });
                projection.semantics.actions =
                    activatable(tab.closable && enabled(tree, tab.header));
                projector.project(tree, control.spec, close, Some(CLOSE), projection);
                tree.set_control_hidden(close, !tab.closable);
            }
            activation(tree, tab.header, FocusMode::All, self.control_keys());
            projector.project(tree, control.spec, tab.header, Some(TAB), projection);
        }
        for part in control
            .parts
            .iter()
            .filter(|part| part.owner.part == DIRTY_INDICATOR)
        {
            let tab = control
                .part_key(part.node)
                .and_then(|key| self.tabs.iter().find(|tab| tab.key == key));
            let mut projection = Projection::default();
            projection.attr(
                "data-dirty",
                if tab.is_some_and(|tab| tab.dirty) {
                    "true"
                } else {
                    "false"
                },
            );
            projection.attr(
                "data-closable",
                if tab.is_some_and(|tab| tab.closable) {
                    "true"
                } else {
                    "false"
                },
            );
            projector.project(
                tree,
                control.spec,
                part.node,
                Some(DIRTY_INDICATOR),
                projection,
            );
        }
        let panel = selected.and_then(|tab| tab.panel);
        for part in control.parts.iter().filter(|part| part.owner.part == PANEL) {
            let active = Some(part.node) == panel;
            let mut projection = Projection {
                active,
                state: Some(if active { "active" } else { "inactive" }),
                ..Default::default()
            };
            if let Some(index) = self
                .tabs
                .iter()
                .position(|tab| tab.panel == Some(part.node))
            {
                projection.semantics.labelled_by = Some(self.tabs[index].header);
            }
            projector.project(tree, control.spec, part.node, Some(PANEL), projection);
            tree.set_control_hidden(part.node, !active);
        }
        if let Some(node) = control.part(INDICATOR) {
            tree.set_control_hidden(node, selected.is_none() || !self.indicator.valid(node));
            projector.project(
                tree,
                control.spec,
                node,
                Some(INDICATOR),
                Projection {
                    attrs: smallvec::smallvec![("data-orientation", direction.into())],
                    semantics: fret_core::semantics::ControlSemantics {
                        inert: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            );
        }
    }
}

pub(crate) fn enabled(tree: &UiTree, node: NodeId) -> bool {
    tree.can_interact_in(tree.interaction_root(node), node, Interaction::Restore)
}

#[derive(Debug, Default)]
pub(crate) struct Indicator {
    from: Option<[f32; 2]>,
    value: Option<[f32; 2]>,
    target: Option<[f32; 2]>,
    elapsed: Duration,
    duration: Duration,
    transformed: bool,
    axis: usize,
    applied: Option<IndicatorStyle>,
}

#[derive(Debug)]
struct IndicatorStyle {
    node: NodeId,
    axis: usize,
    authored: [Option<Length>; 3],
    written: [Option<Length>; 3],
}

fn indicator_fields(style: &mut fret_core::NodeStyle, axis: usize) -> [Option<Length>; 3] {
    if axis == 0 {
        [style.inset.left, style.inset.right, Some(style.width)]
    } else {
        [
            Some(style.inset.top),
            Some(style.inset.bottom),
            Some(style.height),
        ]
    }
}

fn set_indicator_fields(
    style: &mut fret_core::NodeStyle,
    axis: usize,
    fields: [Option<Length>; 3],
) {
    let [first, second, size] = fields;
    if axis == 0 {
        style.inset.left = first;
        style.inset.right = second;
        style.width = size.unwrap_or(Length::Auto);
    } else {
        style.inset.top = first.unwrap_or(Length::Auto);
        style.inset.bottom = second.unwrap_or(Length::Auto);
        style.height = size.unwrap_or(Length::Auto);
    }
}

impl Indicator {
    pub fn valid(&self, node: NodeId) -> bool {
        self.value.is_some()
            && self
                .applied
                .as_ref()
                .is_some_and(|style| style.node == node)
    }

    pub fn clear(&mut self) {
        self.from = None;
        self.value = None;
        self.target = None;
        self.elapsed = Duration::ZERO;
    }

    pub fn update(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        header: NodeId,
        orientation: Orientation,
    ) -> Option<[f32; 2]> {
        if self
            .applied
            .as_ref()
            .is_some_and(|style| style.node != node)
        {
            self.applied = None;
            self.clear();
        }
        let parent = tree.parent(node)?;
        let axis = usize::from(orientation == Orientation::Vertical);
        let parent_bounds = tree.bounds(parent)?;
        let header_rect = if self.transformed {
            tree.visual_bounds(header)?
        } else {
            tree.bounds(header)?
        };
        if header_rect.width <= 0.0 || header_rect.height <= 0.0 {
            return None;
        }
        let start = [header_rect.x, header_rect.y];
        let end = [start[0] + header_rect.width, start[1] + header_rect.height];
        let projected = if self.transformed {
            let corners = [start, end, [start[0], end[1]], [end[0], start[1]]];
            let mut first = f32::INFINITY;
            let mut last = f32::NEG_INFINITY;
            for corner in corners {
                let point = tree.layout_point(parent, corner)?[axis];
                first = first.min(point);
                last = last.max(point);
            }
            [first + tree.scroll_offset(parent)[axis], last - first]
        } else {
            [start[axis], [header_rect.width, header_rect.height][axis]]
        };
        if projected[1] <= 0.0 || !projected.iter().all(|value| value.is_finite()) {
            return None;
        }
        let parent_border = tree.box_model(parent).map_or(0.0, |model| {
            if axis == 0 {
                model.padding.x - model.border.x
            } else {
                model.padding.y - model.border.y
            }
        });
        let target = [
            projected[0] - [parent_bounds.x, parent_bounds.y][axis] - parent_border,
            projected[1],
        ];
        if self.target != Some(target) {
            self.from = self.value;
            self.target = Some(target);
            self.elapsed = Duration::ZERO;
        }
        if self.value.is_none()
            || self.duration.is_zero()
            || tree.reduced_motion()
            || self.axis != axis
        {
            self.value = Some(target);
            self.from = Some(target);
            self.elapsed = self.duration;
        }
        self.axis = axis;
        self.value
    }

    pub fn advance(&mut self, elapsed: Duration) {
        let (Some(from), Some(target)) = (self.from, self.target) else {
            return;
        };
        self.elapsed = self.elapsed.saturating_add(elapsed).min(self.duration);
        if self.elapsed == self.duration {
            self.value = Some(target);
            return;
        }
        let fraction = self.elapsed.as_secs_f32() / self.duration.as_secs_f32();
        let eased = fraction * fraction * (3.0 - 2.0 * fraction);
        self.value = Some(std::array::from_fn(|index| {
            from[index] + (target[index] - from[index]) * eased
        }));
    }

    pub fn moving(&self) -> bool {
        self.value != self.target
    }

    pub fn apply(&mut self, tree: &mut UiTree, node: NodeId) {
        if let Some([start, length]) = self.value
            && let Ok(mut marker) = tree.node_mut(node)
        {
            let _ = marker.edit_style(|style| {
                style.position = Position::Absolute;
                style.pointer_filter = PointerFilter::IgnoreTree;
                style.focus_mode = FocusMode::None;
                let previous = self.applied.take();
                if let Some(previous) = previous.as_ref().filter(|old| old.axis != self.axis) {
                    let current = indicator_fields(style, previous.axis);
                    let restored = std::array::from_fn(|index| {
                        if current[index] == previous.written[index] {
                            previous.authored[index]
                        } else {
                            current[index]
                        }
                    });
                    set_indicator_fields(style, previous.axis, restored);
                }
                let current = indicator_fields(style, self.axis);
                let authored =
                    previous
                        .filter(|old| old.axis == self.axis)
                        .map_or(current, |old| {
                            std::array::from_fn(|index| {
                                if current[index] == old.written[index] {
                                    old.authored[index]
                                } else {
                                    current[index]
                                }
                            })
                        });
                let written = [
                    Some(Length::Px(start)),
                    Some(Length::Auto),
                    Some(Length::Px(length)),
                ];
                set_indicator_fields(style, self.axis, written);
                self.applied = Some(IndicatorStyle {
                    node,
                    axis: self.axis,
                    authored,
                    written,
                });
            });
        }
    }
}
