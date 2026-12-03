use std::time::Duration;

use fret_core::{
    ChangeReason, EditPhase, FocusMode, NodeId, PointerFilter, PseudoState, SeatId, UiTree,
    behaviors::KeepLifecycle,
    input::{ControlKeys, KeyCode},
    layout::{Length, Position},
    semantics::{Orientation, SemanticsRole as Role},
};
use fret_data::{
    DataStore, SandboxTags, UiValue,
    patch::MountedBlueprint,
    schema::{PropSpec, PropType},
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    ControlKind, ControlPartSpec, ControlPortSpec, ControlProjector, ControlReadView, ControlSpec,
    ControlState, EditProposal, EffectOp, PartBinding, PartCardinality as Count, PortKind,
    StepOutput,
    projector::{Projection, activatable, activation},
    registry::{
        CLOSE, INDICATOR, PANEL, STRIP, TAB, action_port, project, schema_parts, value_ports,
    },
};

const VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::String);
const PARTS: [ControlPartSpec; 5] = [
    ControlPartSpec::new(STRIP.0, Count::ZeroOrOne),
    ControlPartSpec::new(TAB.0, Count::OneOrMore),
    ControlPartSpec::new(PANEL.0, Count::ZeroOrMore),
    ControlPartSpec::new(CLOSE.0, Count::ZeroOrMore),
    ControlPartSpec::new(INDICATOR.0, Count::ZeroOrOne),
];
const STATUS: &[&str] = &["data-state", "data-invalid", "data-disabled"];
const ORIENTED: &[&str] = &["data-orientation", "data-invalid", "data-disabled"];
const SELECTION: &[&str] = &["data-state", "data-active", "data-invalid", "data-disabled"];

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
            "keep-lifecycle",
            PropType::Enum(&["keep", "release", "destroy"]),
        ),
        PropSpec::new(
            "indicator-space",
            PropType::Enum(&["layout", "transformed"]),
        ),
        PropSpec::new("indicator-duration", PropType::Scalar),
    ],
    projections: &[
        project(None, Role::Tabs, PseudoState::INVALID, ORIENTED),
        project(Some(STRIP), Role::Tabs, PseudoState::INVALID, ORIENTED),
        project(
            Some(TAB),
            Role::Tab,
            PseudoState::SELECTED.union(PseudoState::INVALID),
            SELECTION,
        ),
        project(Some(PANEL), Role::TabPanel, PseudoState::INVALID, SELECTION),
        project(Some(CLOSE), Role::Button, PseudoState::empty(), STATUS),
        project(Some(INDICATOR), Role::Box, PseudoState::empty(), &[]),
    ],
    focus_owner: Some(TAB),
    active_descendant_target: None,
    keyed_parts: &[TAB, PANEL, CLOSE],
    visual_outputs: ORIENTED,
    parked_input_keepalive: true,
};

#[derive(Debug)]
pub(crate) struct Tabs {
    pub tabs: SmallVec<[Tab; 4]>,
    pub orientation: Orientation,
    pub automatic: bool,
    pub roving: Option<NodeId>,
    pub selected: Option<SmolStr>,
    pub recent: SmallVec<[SmolStr; 4]>,
    pub lifecycle: KeepLifecycle,
    pub indicator: Indicator,
}

impl Default for Tabs {
    fn default() -> Self {
        Self {
            tabs: SmallVec::new(),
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

#[derive(Debug)]
pub(crate) struct Tab {
    pub key: SmolStr,
    pub header: NodeId,
    pub panel: Option<NodeId>,
    pub close: Option<NodeId>,
    pub closable: bool,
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
        if view.writable && (!navigate || state.automatic) {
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
        let panels: FxHashMap<_, _> = parts
            .iter()
            .filter(|part| part.owner.part == PANEL)
            .filter_map(|part| Some((keys.get(&part.node)?, part.node)))
            .collect();
        self.tabs.clear();
        self.tabs.extend(
            parts
                .iter()
                .filter(|part| part.owner.part == TAB)
                .filter_map(|part| {
                    let key = keys.get(&part.node)?;
                    let close = parts
                        .iter()
                        .find(|close| {
                            close.owner.part == CLOSE
                                && (std::iter::successors(tree.parent(close.node), |&node| {
                                    tree.parent(node)
                                })
                                .take_while(|&node| node != root)
                                .any(|node| node == part.node)
                                    || mount
                                        .active_prop(store, close.node, "item-key")
                                        .and_then(|value| value.as_str().map(SmolStr::new))
                                        .as_ref()
                                        == Some(key))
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
                    })
                }),
        );
        self.tabs
            .sort_by_cached_key(|tab| crate::runtime::authored_order(tree, root, tab.header));
    }

    fn control_keys(&self) -> ControlKeys {
        ControlKeys::EDGES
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
        for (node, part) in
            std::iter::once((control.root, None)).chain(strip.map(|node| (node, Some(STRIP))))
        {
            let mut projection = Projection {
                pseudo: control.projected_state(),
                ..Default::default()
            };
            projection.semantics.orientation = Some(self.orientation);
            projector.project(tree, control.spec, node, part, projection);
        }

        let accepted = self.selected.as_deref();
        let displayed = control.displayed_value().as_str();
        let selected = self
            .tabs
            .iter()
            .find(|tab| Some(tab.key.as_str()) == accepted);
        let tab_stop = self
            .roving
            .and_then(|node| self.tabs.iter().find(|tab| tab.header == node))
            .filter(|tab| enabled(tree, tab.header))
            .or(selected)
            .or_else(|| {
                self.tabs.iter().find(|tab| {
                    !tree
                        .pseudo_state(tab.header)
                        .contains(PseudoState::DISABLED)
                })
            });
        for tab in &self.tabs {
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
            projection.semantics.controls.extend(tab.panel);
            projection.semantics.actions = activatable(control.port.writable());
            let focus = if tab_stop.is_some_and(|entry| entry.header == tab.header) {
                FocusMode::All
            } else {
                FocusMode::Click
            };
            if let Some(close) = tab.close {
                activation(tree, close, FocusMode::All, ControlKeys::empty());
                projector.project(
                    tree,
                    control.spec,
                    close,
                    Some(CLOSE),
                    Projection {
                        semantics: fret_core::semantics::ControlSemantics {
                            actions: activatable(tab.closable && enabled(tree, tab.header)),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                );
            }
            activation(tree, tab.header, focus, self.control_keys());
            projector.project(tree, control.spec, tab.header, Some(TAB), projection);
        }
        let panel = selected.and_then(|tab| tab.panel);
        for part in control.parts.iter().filter(|part| part.owner.part == PANEL) {
            let active = Some(part.node) == panel;
            let projection = Projection {
                active,
                state: Some(if active { "active" } else { "inactive" }),
                ..Default::default()
            };
            projector.project(tree, control.spec, part.node, Some(PANEL), projection);
            tree.set_control_hidden(part.node, !active);
        }
        if let Some(node) = control.part(INDICATOR) {
            tree.set_control_hidden(node, selected.is_none());
            projector.project(
                tree,
                control.spec,
                node,
                Some(INDICATOR),
                Projection {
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
    !tree.pseudo_state(node).contains(PseudoState::DISABLED)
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
}

impl Indicator {
    pub fn update(
        &mut self,
        tree: &UiTree,
        node: NodeId,
        header: NodeId,
        orientation: Orientation,
    ) -> Option<[f32; 2]> {
        let parent = tree.parent(node)?;
        let axis = usize::from(orientation == Orientation::Vertical);
        let parent_bounds = tree.bounds(parent)?;
        let header_rect = if self.transformed {
            tree.visual_bounds(header)?
        } else {
            tree.bounds(header)?
        };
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
            return self.value;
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
        let fraction = if self.duration.is_zero() {
            1.0
        } else {
            self.elapsed.as_secs_f32() / self.duration.as_secs_f32()
        };
        let eased = fraction * fraction * (3.0 - 2.0 * fraction);
        self.value = Some(std::array::from_fn(|index| {
            from[index] + (target[index] - from[index]) * eased
        }));
    }

    pub fn moving(&self) -> bool {
        self.value != self.target
    }

    pub fn apply(&self, tree: &mut UiTree, node: NodeId) {
        if let Some([start, length]) = self.value
            && let Ok(mut marker) = tree.node_mut(node)
        {
            let _ = marker.edit_style(|style| {
                style.position = Position::Absolute;
                style.pointer_filter = PointerFilter::IgnoreTree;
                style.focus_mode = FocusMode::None;
                if self.axis == 0 {
                    style.inset.left = Some(Length::Px(start));
                    style.inset.right = Some(Length::Auto);
                    style.width = Length::Px(length);
                } else {
                    style.inset.top = Length::Px(start);
                    style.inset.bottom = Length::Auto;
                    style.height = Length::Px(length);
                }
            });
        }
    }
}
