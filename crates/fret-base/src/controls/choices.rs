use std::time::Duration;

use fret_core::{
    ChangeSource, FocusMode, InputEvent, KeyCode, NodeId, PointerButton, PointerId,
    PseudoState as P, SeatId, UiTree,
    behaviors::{FocusScope, Interaction},
    input::{ControlKeys, NavDirection, PointerCapture},
    semantics::{Orientation, SemanticsRole as Role},
};
use fret_data::{
    DataStore, SandboxTags, UiValue,
    schema::{PropSpec, PropType},
};
use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use super::{BaseRuntime, input::RoutedInput, next_roving, orientation, roving_keys, within};
use crate::{
    ControlEvent, ControlId, ControlInput, ControlKind, ControlPartSpec, ControlPortSpec,
    ControlProjector, ControlSpec, ControlState, EditKey, PartCardinality as Count, PortKind,
    controls::Behavior,
    projector::{Projection, activatable, activation},
    registry::{INPUT, ITEM, TRIGGER, action_port, project, schema_parts, value_ports},
};

const PRESS: &str = "press";
const TRIGGER_PARTS: [ControlPartSpec; 1] = [ControlPartSpec::new(TRIGGER.0, Count::One)];
const ITEM_PARTS: [ControlPartSpec; 1] = [ControlPartSpec::new(ITEM.0, Count::OneOrMore)];
const CHECK_GROUP_PARTS: [ControlPartSpec; 2] = [
    ControlPartSpec::new(TRIGGER.0, Count::ZeroOrOne),
    ControlPartSpec::new(ITEM.0, Count::OneOrMore),
];
const STATUS: &[&str] = &["data-state", "data-invalid", "data-disabled"];
const GROUP_STATUS: &[&str] = &["data-orientation", "data-invalid", "data-disabled"];
const HOLD_STATUS: &[&str] = &[
    "data-state",
    "data-progress",
    "data-active",
    "data-disabled",
];
const ORIENTATION: PropSpec =
    PropSpec::new("orientation", PropType::Enum(&["horizontal", "vertical"]));
const CHECKED: P = P::CHECKED.union(P::INDETERMINATE).union(P::INVALID);
const ON_OFF: P = P::CHECKED.union(P::INVALID);
const BOOL: ControlPortSpec = ControlPortSpec::value(PortKind::Bool);
const VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::Value);
const KEY: ControlPortSpec = ControlPortSpec::value(PortKind::String);

pub(crate) const BUTTON: ControlSpec = ControlSpec {
    tag: "base_button",
    kind: ControlKind::Button,
    sandbox_tag: SandboxTags::BOX,
    parts: &TRIGGER_PARTS,
    ports: &[action_port(PRESS)],
    schema_parts: &schema_parts(TRIGGER_PARTS),
    properties: &[],
    projections: &[project(Some(TRIGGER), Role::Button, P::empty(), STATUS)],
    focus_owner: Some(TRIGGER),
    active_descendant_target: None,
    keyed_parts: &[],
    visual_outputs: STATUS,
    parked_input_keepalive: false,
};

pub(crate) const HOLD_BUTTON: ControlSpec = ControlSpec {
    tag: "hold_button",
    kind: ControlKind::HoldButton,
    properties: &[
        PropSpec::new("hold-ms", PropType::Scalar),
        PropSpec::new("cancel-threshold", PropType::Scalar),
    ],
    projections: &[
        project(None, Role::Box, P::empty(), HOLD_STATUS),
        project(Some(TRIGGER), Role::Button, P::empty(), HOLD_STATUS),
    ],
    visual_outputs: HOLD_STATUS,
    ..BUTTON
};

pub(crate) const SWITCH: ControlSpec = ControlSpec {
    tag: "switch",
    kind: ControlKind::Switch,
    ports: &value_ports(BOOL),
    properties: &BOOL.value_properties(),
    projections: &[
        project(None, Role::Box, CHECKED, STATUS),
        project(Some(TRIGGER), Role::Switch, CHECKED, STATUS),
    ],
    ..BUTTON
};

pub(crate) const CHECKBOX: ControlSpec = ControlSpec {
    tag: "checkbox",
    kind: ControlKind::Checkbox,
    ports: &value_ports(VALUE),
    properties: &VALUE.value_properties(),
    projections: &[
        project(None, Role::Box, CHECKED, STATUS),
        project(Some(TRIGGER), Role::CheckBox, CHECKED, STATUS),
    ],
    ..BUTTON
};

pub(crate) const CHECKBOX_GROUP: ControlSpec = ControlSpec {
    tag: "checkbox_group",
    kind: ControlKind::CheckboxGroup,
    parts: &CHECK_GROUP_PARTS,
    schema_parts: &schema_parts(CHECK_GROUP_PARTS),
    projections: &[
        project(None, Role::Group, CHECKED, STATUS),
        project(Some(TRIGGER), Role::CheckBox, CHECKED, STATUS),
        project(Some(ITEM), Role::CheckBox, CHECKED, STATUS),
    ],
    focus_owner: Some(ITEM),
    keyed_parts: &[ITEM],
    ..CHECKBOX
};

pub(crate) const RADIO_GROUP: ControlSpec = ControlSpec {
    tag: "radio_group",
    kind: ControlKind::RadioGroup,
    parts: &ITEM_PARTS,
    ports: &value_ports(KEY),
    schema_parts: &schema_parts(ITEM_PARTS),
    properties: &[
        KEY.value_properties()[0],
        KEY.value_properties()[1],
        ORIENTATION,
    ],
    projections: &[
        project(None, Role::RadioGroup, P::INVALID, GROUP_STATUS),
        project(Some(ITEM), Role::RadioButton, ON_OFF, STATUS),
    ],
    focus_owner: Some(ITEM),
    keyed_parts: &[ITEM],
    visual_outputs: GROUP_STATUS,
    ..CHECKBOX
};

pub(crate) const TOGGLE_GROUP: ControlSpec = ControlSpec {
    tag: "toggle_group",
    kind: ControlKind::ToggleGroup,
    ports: &value_ports(VALUE),
    properties: &[
        VALUE.value_properties()[0],
        VALUE.value_properties()[1],
        ORIENTATION,
        PropSpec::new("multiple", PropType::Bool),
        PropSpec::new("allow-empty", PropType::Bool),
    ],
    projections: &[
        project(None, Role::Group, P::INVALID, GROUP_STATUS),
        project(Some(ITEM), Role::Button, ON_OFF, STATUS),
    ],
    ..RADIO_GROUP
};

pub(crate) const TOOLBAR: ControlSpec = ControlSpec {
    tag: "toolbar",
    kind: ControlKind::Toolbar,
    ports: &[],
    properties: &[ORIENTATION],
    projections: &[project(None, Role::Toolbar, P::empty(), GROUP_STATUS)],
    ..RADIO_GROUP
};

#[derive(Debug)]
pub(crate) struct Choices {
    kind: ControlKind,
    orientation: Orientation,
    multiple: bool,
    allow_empty: bool,
    focus_order: Vec<NodeId>,
    preferred: Option<NodeId>,
    hold_duration: Duration,
    cancel_threshold: f32,
    hold: Option<Hold>,
}

#[derive(Debug, Clone, Copy)]
struct Hold {
    surface: NodeId,
    target: NodeId,
    seat: SeatId,
    source: ChangeSource,
    generation: u32,
    input: HoldInput,
    duration: Duration,
    elapsed: Duration,
}

#[derive(Debug, Clone, Copy)]
enum HoldInput {
    Pointer { id: PointerId, start: [f32; 2] },
    Key(HoldKey),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HoldKey {
    Enter,
    NumpadEnter,
    Space,
    GamepadSouth,
}

impl HoldKey {
    fn from_key(key: &KeyCode) -> Option<Self> {
        Some(match key {
            KeyCode::Enter => Self::Enter,
            KeyCode::NumpadEnter => Self::NumpadEnter,
            KeyCode::Space => Self::Space,
            KeyCode::GamepadSouth => Self::GamepadSouth,
            _ => return None,
        })
    }
}

impl Hold {
    fn live(self, tree: &UiTree, control: &ControlState) -> bool {
        self.generation == control.generation
            && control.part(TRIGGER) == Some(self.target)
            && tree.window_has_focus(self.surface)
            && tree.can_interact_for_seat(
                self.surface,
                self.seat,
                self.target,
                Interaction::Activate,
            )
            && match self.input {
                HoldInput::Pointer { id, .. } => {
                    tree.pointer_capture(id)
                        .is_some_and(|capture| capture.target == self.target)
                        && tree.pointer_press_count(id).is_none()
                }
                HoldInput::Key(_) => tree.focused_for_seat(self.seat) == Some(self.target),
            }
    }

    fn cancelled_by(self, tree: &UiTree, event: &InputEvent, threshold: f32) -> bool {
        match (event, self.input) {
            (InputEvent::KeyDown { stroke, .. }, _) if stroke.key == KeyCode::Escape => true,
            (InputEvent::Cancel { seat, .. }, _) => *seat == self.seat,
            (InputEvent::KeyUp { stroke }, HoldInput::Key(key)) => {
                HoldKey::from_key(&stroke.key) == Some(key)
            }
            (
                InputEvent::PointerLeave { id } | InputEvent::PointerCancel { id },
                HoldInput::Pointer { id: held, .. },
            ) => *id == held,
            (
                InputEvent::PointerMove { id, point, .. },
                HoldInput::Pointer {
                    id: held, start, ..
                },
            ) if *id == held => {
                let [dx, dy] = [point[0] - start[0], point[1] - start[1]];
                dx.hypot(dy) > threshold
                    || tree
                        .hit_test(self.surface, *point)
                        .is_none_or(|hit| !within(tree, hit, self.target))
            }
            _ => false,
        }
    }
}

impl Choices {
    pub(crate) fn new(kind: ControlKind) -> Self {
        Self {
            kind,
            orientation: Orientation::Horizontal,
            multiple: kind == ControlKind::CheckboxGroup,
            allow_empty: true,
            focus_order: Vec::new(),
            preferred: None,
            hold_duration: Duration::from_millis(600),
            cancel_threshold: 12.0,
            hold: None,
        }
    }

    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.orientation = orientation(&prop("orientation"), Orientation::Horizontal);
        self.multiple = self.kind == ControlKind::CheckboxGroup
            || self.kind == ControlKind::ToggleGroup && prop("multiple").as_bool() == Some(true);
        self.allow_empty = prop("allow-empty").as_bool().unwrap_or(true);
        let scalar = |name| {
            match prop(name) {
                UiValue::F64(value) => Some(value),
                UiValue::I64(value) => Some(value as f64),
                _ => None,
            }
            .filter(|value| value.is_finite())
        };
        if self.kind == ControlKind::HoldButton {
            self.hold_duration = scalar("hold-ms")
                .filter(|value| *value > 0.0)
                .and_then(|value| Duration::try_from_secs_f64(value / 1000.0).ok())
                .filter(|duration| !duration.is_zero())
                .unwrap_or(Duration::from_millis(600));
            self.cancel_threshold = scalar("cancel-threshold")
                .map(|value| value as f32)
                .filter(|value| value.is_finite() && *value >= 0.0)
                .unwrap_or(12.0);
        }
    }

    pub(crate) fn default_value(&self) -> UiValue {
        match self.kind {
            ControlKind::Switch | ControlKind::Checkbox => UiValue::Bool(false),
            _ if self.multiple => UiValue::from(Vec::<UiValue>::new()),
            _ => UiValue::Null,
        }
    }

    pub(crate) fn accepts(&self, value: &UiValue) -> bool {
        match self.kind {
            ControlKind::Switch => matches!(value, UiValue::Bool(_)),
            ControlKind::Checkbox => matches!(value, UiValue::Bool(_) | UiValue::Null),
            _ if self.multiple => value
                .as_list()
                .is_some_and(|items| items.iter().all(|item| item.as_str().is_some())),
            ControlKind::RadioGroup | ControlKind::ToggleGroup => {
                matches!(value, UiValue::Str(_) | UiValue::Null)
            }
            _ => false,
        }
    }

    fn roves(&self) -> bool {
        matches!(
            self.kind,
            ControlKind::RadioGroup | ControlKind::ToggleGroup | ControlKind::Toolbar
        )
    }

    fn control_keys(&self) -> ControlKeys {
        if self.kind == ControlKind::RadioGroup {
            roving_keys(Orientation::Horizontal) | roving_keys(Orientation::Vertical)
        } else {
            roving_keys(self.orientation)
        }
    }

    fn selection(
        &self,
        tree: &UiTree,
        control: &ControlState,
        surface: NodeId,
        seat: SeatId,
        target: NodeId,
    ) -> Option<UiValue> {
        if matches!(self.kind, ControlKind::Switch | ControlKind::Checkbox) {
            return (control.part(TRIGGER) == Some(target))
                .then(|| UiValue::Bool(control.accepted != UiValue::Bool(true)));
        }
        if !matches!(
            self.kind,
            ControlKind::RadioGroup | ControlKind::ToggleGroup | ControlKind::CheckboxGroup
        ) {
            return None;
        }
        let current = control.accepted_value();
        if self.multiple {
            let values = current.as_list().unwrap_or_default();
            let mut selected: Vec<_> = values.to_vec();
            if self.kind == ControlKind::CheckboxGroup && control.part(TRIGGER) == Some(target) {
                let keys: Vec<_> = items(control)
                    .filter(|(node, _)| {
                        tree.can_interact_for_seat(surface, seat, *node, Interaction::Edit)
                    })
                    .map(|(_, key)| key)
                    .collect();
                if keys.is_empty() {
                    return None;
                }
                let current = selection_keys(current);
                if keys.iter().all(|key| current.contains(key)) {
                    let keys: FxHashSet<_> = keys.into_iter().collect();
                    selected.retain(|value| value.as_str().is_none_or(|key| !keys.contains(key)));
                } else {
                    let mut current = current;
                    selected.extend(
                        keys.into_iter()
                            .filter(|key| current.insert(key))
                            .map(UiValue::from),
                    );
                }
            } else {
                let key = item_key(control, target)?;
                if values.iter().any(|value| value.as_str() == Some(key)) {
                    if self.kind == ControlKind::ToggleGroup
                        && !self.allow_empty
                        && values.iter().all(|value| value.as_str() == Some(key))
                    {
                        return None;
                    }
                    selected.retain(|value| value.as_str() != Some(key));
                } else {
                    selected.push(UiValue::from(key));
                }
            }
            return Some(UiValue::from(selected));
        }
        let key = item_key(control, target)?;
        if current.as_str() != Some(key) {
            return Some(UiValue::from(key));
        }
        (self.kind == ControlKind::ToggleGroup && self.allow_empty).then_some(UiValue::Null)
    }

    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let mut root = Projection {
            pseudo: control.projected_state(),
            ..Default::default()
        };
        if self.roves() {
            root.semantics.orientation = Some(self.orientation);
            tree.set_control_keys(control.root, self.control_keys());
        }
        let value = control.accepted_value();
        let selected = selection_keys(value);
        let check = match self.kind {
            ControlKind::Switch => Some(value.as_bool() == Some(true)),
            ControlKind::Checkbox => value.as_bool(),
            ControlKind::CheckboxGroup => {
                let enabled = |node| !tree.pseudo_state(node).contains(P::DISABLED);
                let group_disabled = !enabled(control.root);
                let (total, checked) = items(control)
                    .filter(|(node, _)| group_disabled || enabled(*node))
                    .fold((0, 0), |(total, checked), (_, key)| {
                        (total + 1, checked + usize::from(selected.contains(key)))
                    });
                if checked == 0 {
                    Some(false)
                } else if checked == total {
                    Some(true)
                } else {
                    None
                }
            }
            _ => Some(false),
        };
        self.project_state(&mut root, check);
        projector.project(tree, control.spec, control.root, None, root);
        if let Some(trigger) = control.part(TRIGGER) {
            activation(tree, trigger, FocusMode::All, ControlKeys::empty());
            let mut projection = Projection {
                pseudo: control.projected_state(),
                ..Default::default()
            };
            self.project_state(&mut projection, check);
            projection.semantics.actions = activatable(match self.kind {
                ControlKind::HoldButton => false,
                ControlKind::Button => {
                    control.actions.contains_key(&(PRESS, trigger))
                        || control.actions.contains_key(&(PRESS, control.root))
                }
                _ => control.writable(),
            });
            if self.kind == ControlKind::CheckboxGroup {
                projection
                    .semantics
                    .controls
                    .extend(items(control).map(|(node, _)| node));
            }
            projector.project(tree, control.spec, trigger, Some(TRIGGER), projection);
        }
        if self.kind == ControlKind::Toolbar {
            return;
        }
        for binding in control
            .parts
            .iter()
            .filter(|binding| binding.owner.part == ITEM)
        {
            let node = binding.node;
            let key = control.keys.get(&node).map(|key| key.as_str());
            let checked = key.is_some_and(|key| selected.contains(key));
            let mut projection = Projection {
                pseudo: control.projected_state(),
                ..Default::default()
            };
            projection.pseudo.set(P::CHECKED, checked);
            projection.state = Some(if checked { "checked" } else { "unchecked" });
            projection.semantics.actions = activatable(key.is_some() && control.writable());
            activation(
                tree,
                node,
                if key.is_some() {
                    FocusMode::All
                } else {
                    FocusMode::None
                },
                ControlKeys::empty(),
            );
            projector.project(tree, control.spec, node, Some(ITEM), projection);
        }
    }

    fn project_state(&self, projection: &mut Projection, check: Option<bool>) {
        match self.kind {
            ControlKind::Switch | ControlKind::Checkbox | ControlKind::CheckboxGroup => {
                projection.pseudo.set(P::CHECKED, check == Some(true));
                projection.pseudo.set(P::INDETERMINATE, check.is_none());
                projection.state = Some(match (self.kind, check) {
                    (ControlKind::Switch, Some(true)) => "on",
                    (ControlKind::Switch, _) => "off",
                    (_, Some(true)) => "checked",
                    (_, Some(false)) => "unchecked",
                    (_, None) => "mixed",
                });
            }
            ControlKind::HoldButton => {
                let (progress, state) = self.hold.map_or((0.0, "idle"), |hold| {
                    if hold.elapsed == hold.duration {
                        (1.0, "complete")
                    } else {
                        let fraction = hold.elapsed.as_secs_f64() / hold.duration.as_secs_f64();
                        (fraction.min(1.0_f64.next_down()), "holding")
                    }
                });
                projection.active = self.hold.is_some();
                projection.state = Some(state);
                projection.attr("data-progress", smol_str::format_smolstr!("{progress}"));
            }
            _ => {}
        }
    }
}

fn item_key(control: &ControlState, target: NodeId) -> Option<&str> {
    control
        .parts
        .iter()
        .any(|binding| binding.node == target && binding.owner.part == ITEM)
        .then(|| control.keys.get(&target))
        .flatten()
        .map(|key| key.as_str())
}

fn items(control: &ControlState) -> impl Iterator<Item = (NodeId, &str)> {
    control
        .parts
        .iter()
        .filter(|binding| binding.owner.part == ITEM)
        .filter_map(|binding| Some((binding.node, control.keys.get(&binding.node)?.as_str())))
}

fn selection_keys(value: &UiValue) -> FxHashSet<&str> {
    if let Some(values) = value.as_list() {
        values.iter().filter_map(UiValue::as_str).collect()
    } else {
        value.as_str().into_iter().collect()
    }
}

impl BaseRuntime {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn activate_choices(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        id: ControlId,
        target: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> Option<EditKey> {
        let control = self.controls.get(id)?;
        let Behavior::Choices(choices) = &control.behavior else {
            return None;
        };
        if !tree.can_interact_for_seat(surface, seat, target, Interaction::Activate) {
            return None;
        }
        if choices.kind == ControlKind::Button && control.part(TRIGGER) == Some(target) {
            return self.emit_control_action(tree, id, target, surface, seat, source, PRESS, None);
        }
        let value = choices.selection(tree, control, surface, seat, target)?;
        self.handle_with_reason(
            tree,
            store,
            surface,
            ControlInput {
                target,
                source,
                seat,
                event: ControlEvent::Commit(value),
            },
            fret_core::ChangeReason::TriggerToggle,
        )
    }

    pub(super) fn sync_choices(&mut self, tree: &mut UiTree, id: ControlId) {
        let Some(control) = self.controls.get(id) else {
            return;
        };
        let Behavior::Choices(choices) = &control.behavior else {
            return;
        };
        if choices.hold.is_some_and(|hold| !hold.live(tree, control)) {
            self.end_hold(tree, id);
            return;
        }
        if !choices.roves() {
            return;
        }
        let root = control.root;
        let toolbar = choices.kind == ControlKind::Toolbar;
        let order = control
            .parts
            .iter()
            .filter(|part| part.owner.part == ITEM)
            .filter_map(|part| {
                let node = part.node;
                if toolbar {
                    let focus = self
                        .control(node)
                        .and_then(|id| self.controls.get(id))
                        .and_then(|nested| nested.part(TRIGGER).or_else(|| nested.part(INPUT)))
                        .unwrap_or(node);
                    Some(focus)
                } else {
                    control.keys.contains_key(&node).then_some(node)
                }
            });
        let order: Vec<_> = order.collect();
        if toolbar {
            for &node in &order {
                if tree.focus_mode(node) != FocusMode::All {
                    let _ = tree.node_mut(node).and_then(|mut node| {
                        node.edit_style(|style| style.focus_mode = FocusMode::All)
                    });
                }
            }
        }
        let preferred = (choices.kind == ControlKind::RadioGroup)
            .then(|| {
                let selected = control.accepted_value().as_str()?;
                items(control).find_map(|(node, key)| (key == selected).then_some(node))
            })
            .flatten();
        if order == choices.focus_order && preferred == choices.preferred {
            return;
        }
        tree.set_focus_scope(
            root,
            Some(FocusScope {
                roving: true,
                remember_last: true,
                tab_order: order.clone(),
                last_focused: preferred,
                ..Default::default()
            }),
        );
        if let Behavior::Choices(choices) = &mut self.controls[id].behavior {
            choices.focus_order = order;
            choices.preferred = preferred;
        }
    }

    pub(super) fn route_choices(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let event = input.event;
        let seat = event.seat();
        let tree = &mut *input.tree;
        let surface = input.surface;
        let source = tree.active_input_device_for_seat(seat).source();
        let cancelled: SmallVec<[_; 2]> = self
            .timed
            .iter()
            .copied()
            .filter(|&id| {
                let Some(control) = self.controls.get(id) else {
                    return false;
                };
                let Behavior::Choices(choices) = &control.behavior else {
                    return false;
                };
                choices.hold.is_some_and(|hold| {
                    hold.surface == surface
                        && (!hold.live(tree, control)
                            || hold.cancelled_by(tree, event, choices.cancel_threshold))
                })
            })
            .collect();
        for &id in &cancelled {
            self.end_hold(tree, id);
            self.project(tree, id);
        }
        if input.composing {
            return !cancelled.is_empty();
        }
        let started = self.start_hold(tree, surface, event, input.target, source);
        let navigated = self.navigate_choices(tree, input.store, surface, event, source);
        started || navigated || !cancelled.is_empty()
    }

    fn navigate_choices(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        event: &InputEvent,
        source: ChangeSource,
    ) -> bool {
        let Some(id) = tree
            .input_control_key()
            .and_then(|owner| self.control(owner))
        else {
            return false;
        };
        let control = &self.controls[id];
        let Behavior::Choices(choices) = &control.behavior else {
            return false;
        };
        let key = match event {
            InputEvent::KeyDown { stroke, .. } => &stroke.key,
            InputEvent::Navigate { direction, .. } => &KeyCode::Arrow(*direction),
            _ => return false,
        };
        let seat = event.seat();
        let automatic = choices.kind == ControlKind::RadioGroup;
        let orientation = match (automatic, key) {
            (true, KeyCode::Arrow(NavDirection::Left | NavDirection::Right)) => {
                Orientation::Horizontal
            }
            (true, KeyCode::Arrow(NavDirection::Up | NavDirection::Down)) => Orientation::Vertical,
            _ => choices.orientation,
        };
        let focused = tree.focused_for_seat(seat);
        let next = next_roving(
            tree,
            surface,
            seat,
            choices.focus_order.iter().copied(),
            focused,
            key,
            orientation,
        );
        if let Some(next) = next.filter(|node| Some(*node) != focused)
            && tree.navigate_focus_for_seat(surface, seat, next)
            && automatic
            && let Some(value) = choices.selection(tree, control, surface, seat, next)
        {
            self.handle_with_reason(
                tree,
                store,
                surface,
                ControlInput {
                    target: next,
                    source,
                    seat,
                    event: ControlEvent::Commit(value),
                },
                fret_core::ChangeReason::StepKey,
            );
        }
        true
    }

    fn start_hold(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        event: &InputEvent,
        routed: Option<NodeId>,
        source: ChangeSource,
    ) -> bool {
        let (node, input) = match event {
            InputEvent::PointerDown {
                id,
                button: PointerButton::Primary,
                point,
            } => {
                let Some(node) = routed.filter(|&node| {
                    tree.pointer_press_count(*id).is_some()
                        && tree
                            .pointer_capture(*id)
                            .is_some_and(|capture| capture.target == node)
                }) else {
                    return false;
                };
                (
                    node,
                    HoldInput::Pointer {
                        id: *id,
                        start: *point,
                    },
                )
            }
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } if !stroke.modifiers.shortcut() => {
                let Some((key, target)) =
                    HoldKey::from_key(&stroke.key).zip(tree.input_activation())
                else {
                    return false;
                };
                (target, HoldInput::Key(key))
            }
            _ => return false,
        };
        let Some((id, target)) = self.target(tree, node) else {
            return false;
        };
        let control = &self.controls[id];
        let Behavior::Choices(choices) = &control.behavior else {
            return false;
        };
        let seat = event.seat();
        if choices.kind != ControlKind::HoldButton
            || choices.hold.is_some()
            || control.part(TRIGGER) != Some(target)
            || !tree.window_has_focus(surface)
            || !tree.can_interact_for_seat(surface, seat, target, Interaction::Activate)
        {
            return false;
        }
        if let HoldInput::Pointer { id, .. } = input
            && !tree.capture_pointer(PointerCapture {
                id,
                target,
                button: PointerButton::Primary,
                pointer_lock: false,
                cancel_on_escape: true,
            })
        {
            return false;
        }
        let hold = Hold {
            surface,
            target,
            seat,
            source,
            generation: control.generation,
            input,
            duration: choices.hold_duration,
            elapsed: Duration::ZERO,
        };
        if let Behavior::Choices(choices) = &mut self.controls[id].behavior {
            choices.hold = Some(hold);
        }
        self.timed.insert(id);
        tree.request_anim_frame(target);
        self.project(tree, id);
        true
    }

    fn end_hold(&mut self, tree: &mut UiTree, id: ControlId) {
        self.timed.remove(&id);
        if let Behavior::Choices(choices) = &mut self.controls[id].behavior
            && let Some(Hold {
                input: HoldInput::Pointer { id, .. },
                target,
                ..
            }) = choices.hold.take()
            && tree.pointer_press_count(id).is_none()
        {
            let _ = tree.release_pointer_capture(id, target);
        }
    }

    pub(super) fn advance_choices(
        &mut self,
        tree: &mut UiTree,
        _store: &mut DataStore,
        id: ControlId,
        elapsed: Duration,
    ) {
        let control = &self.controls[id];
        let Behavior::Choices(choices) = &control.behavior else {
            return;
        };
        let Some(mut hold) = choices.hold else {
            self.timed.remove(&id);
            return;
        };
        if !hold.live(tree, control) {
            self.end_hold(tree, id);
        } else if hold.elapsed < hold.duration {
            hold.elapsed = hold.elapsed.saturating_add(elapsed).min(hold.duration);
            if let Behavior::Choices(choices) = &mut self.controls[id].behavior {
                choices.hold = Some(hold);
            }
            if hold.elapsed == hold.duration {
                self.emit_control_action(
                    tree,
                    id,
                    hold.target,
                    hold.surface,
                    hold.seat,
                    hold.source,
                    PRESS,
                    None,
                );
            } else {
                tree.request_anim_frame(hold.target);
            }
        } else {
            return;
        }
        self.project(tree, id);
    }
}
