//! Headless keybind & gamepad rebind capture controller.
//!
//! Arms on activation, intercepts the next key chord, mouse button, or gamepad input before
//! normal UI/menu routing can consume or leak it, and cancels cleanly on Escape/Cancel/blur.

use fret_core::{
    ChangeReason, ChangeSource, FocusMode, InputDeviceId, InputEvent, InputResponse,
    InputRoutePolicy, InputRoutingVerdict, NodeId, OccupantId, PseudoState as P, SeatId, SeatStamp,
    UiTree,
    behaviors::Interaction,
    input::{ControlKeys, GamepadAxis, KeyCode, NavDirection, PointerButton},
    semantics::SemanticsRole as R,
};
use fret_data::{
    DataStore, UiValue,
    schema::{PropSpec, PropType},
};
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    BaseRuntime, ControlEvent, ControlId, ControlInput, ControlKind, ControlPartSpec,
    ControlPortSpec, ControlProjector, ControlSpec, ControlState, EditOrigin, PartCardinality,
    PartId, PortKind,
    controls::Behavior,
    projector::Projection,
    registry::{TRIGGER, action_port, project, schema_parts, value_ports},
    runtime::{RoutedInput, within},
};

const LABEL: PartId = PartId("label");
const VALUE: ControlPortSpec = ControlPortSpec::value(PortKind::String);
const PARTS: [ControlPartSpec; 2] = [
    ControlPartSpec::new(TRIGGER.0, PartCardinality::ZeroOrOne),
    ControlPartSpec::new(LABEL.0, PartCardinality::ZeroOrOne),
];
const OUTPUTS: &[&str] = &["data-state", "data-capturing"];
const VALUE_PORTS: [ControlPortSpec; 2] = value_ports(VALUE);

pub(crate) const SPEC: ControlSpec = ControlSpec {
    parts: &PARTS,
    schema_parts: &schema_parts(PARTS),
    ports: &[VALUE_PORTS[0], VALUE_PORTS[1], action_port("cancel")],
    focus_owner: Some(TRIGGER),
    properties: &[
        VALUE.value_properties()[0],
        VALUE.value_properties()[1],
        PropSpec::new("allow-modifiers", PropType::Bool),
    ],
    projections: &[
        project(None, R::Group, P::empty(), OUTPUTS),
        project(Some(TRIGGER), R::Button, P::empty(), OUTPUTS),
        project(Some(LABEL), R::Text, P::empty(), &["data-state"]),
    ],
    visual_outputs: OUTPUTS,
    metadata: crate::spec::TagMetadata::RESETTABLE,
    ..ControlSpec::leaf("input_capture", ControlKind::InputCapture)
};

#[derive(Debug, Clone, Copy)]
struct ArmedCapture {
    surface: NodeId,
    seat_stamp: SeatStamp,
    trigger: OccupantId,
}

impl ArmedCapture {
    fn seat(self) -> SeatId {
        self.seat_stamp.seat
    }

    fn key(self) -> (NodeId, SeatId) {
        (self.surface, self.seat_stamp.seat)
    }

    fn is_live(self, tree: &UiTree, target: NodeId, root: NodeId) -> bool {
        self.trigger.node == target
            && self.trigger.is_live_in(tree)
            && tree.is_seat_stamp_live(self.seat_stamp)
            && tree.focus_surface(self.seat()) == Some(self.surface)
            && capture_route_allowed(tree, self.surface, self.seat(), target)
            && tree.can_interact_for_seat(self.surface, self.seat(), target, Interaction::Edit)
            && tree.focused_for_seat(self.seat()).is_some_and(|focused| {
                within(tree, focused, root)
                    && capture_route_allowed(tree, self.surface, self.seat(), focused)
                    && tree.can_interact_for_seat(
                        self.surface,
                        self.seat(),
                        focused,
                        Interaction::Focus,
                    )
            })
    }
}

#[derive(Debug)]
pub(crate) struct InputCapture {
    allow_modifiers: bool,
    armed: Option<ArmedCapture>,
}

impl Default for InputCapture {
    fn default() -> Self {
        Self {
            allow_modifiers: true,
            armed: None,
        }
    }
}

impl InputCapture {
    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.allow_modifiers = prop("allow-modifiers").as_bool().unwrap_or(true);
    }

    pub(crate) fn default_value(&self) -> UiValue {
        UiValue::Str("".into())
    }

    pub(crate) fn accepts(&self, value: &UiValue) -> bool {
        matches!(value, UiValue::Str(_) | UiValue::Null)
    }

    pub(crate) fn is_armed(&self) -> bool {
        self.armed.is_some()
    }

    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let capturing = self.armed.is_some();
        let state = if capturing { "capturing" } else { "idle" };
        let mut proj = Projection {
            state: Some(state),
            ..Projection::default()
        };
        if capturing {
            proj.attr("data-capturing", "true");
        }
        projector.project(tree, &SPEC, control.root, None, proj);
        if let Some(trigger) = control.part(TRIGGER) {
            let mut trig_proj = Projection {
                state: Some(state),
                ..Projection::default()
            };
            if capturing {
                trig_proj.attr("data-capturing", "true");
            }
            trig_proj.semantics.actions = crate::projector::activatable(true);
            projector.project(tree, &SPEC, trigger, Some(TRIGGER), trig_proj);
            tree.set_control_focus_mode(trigger, Some(FocusMode::All));
            tree.set_control_keys(trigger, ControlKeys::SPACE.union(ControlKeys::ENTER));
        }
        if let Some(label) = control.part(LABEL) {
            projector.project(
                tree,
                &SPEC,
                label,
                Some(LABEL),
                Projection {
                    state: Some(state),
                    ..Projection::default()
                },
            );
        }
    }

    /// Pre-dispatch intercept: resolves an armed `InputCapture` on `(surface, seat)` in O(1)
    /// BEFORE `UiTree::dispatch` runs, so Core shortcuts, focus changes, and pointer capture
    /// cannot observe or leak the captured binding.
    pub(in crate::runtime) fn intercept_pre_dispatch(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        store: &mut DataStore,
        surface: NodeId,
        pointer_device: InputDeviceId,
        event: &InputEvent,
    ) -> Option<InputResponse> {
        if runtime.armed_captures.is_empty() {
            return None;
        }
        if matches!(event, InputEvent::WindowFocus(false)) {
            let blurred: SmallVec<[((NodeId, SeatId), ControlId); 4]> = runtime
                .armed_captures
                .iter()
                .filter_map(|(&key, &id)| (key.0 == surface).then_some((key, id)))
                .collect();
            for (key, id) in blurred {
                runtime.armed_captures.remove(&key);
                if let Some((target, armed)) = Self::armed_state(runtime, id)
                    && armed.key() == key
                {
                    Self::disarm_and_cancel(runtime, tree, id, target, ChangeSource::Programmatic);
                }
            }
            return None;
        }

        let seat = tree.seat_for_input(event, pointer_device);
        let key = (surface, seat);
        let id = *runtime.armed_captures.get(&key)?;
        let Some((allow_modifiers, target, root, writable, armed)) =
            runtime.controls.get(id).and_then(|control| {
                let Behavior::InputCapture(capture) = &control.behavior else {
                    return None;
                };
                let armed = capture.armed?;
                if armed.key() != key {
                    return None;
                }
                let target = control.part(TRIGGER).unwrap_or(control.root);
                Some((
                    capture.allow_modifiers,
                    target,
                    control.root,
                    control.writable(),
                    armed,
                ))
            })
        else {
            runtime.armed_captures.remove(&key);
            return None;
        };

        if !writable || !armed.is_live(tree, target, root) {
            Self::disarm_and_cancel(runtime, tree, id, target, ChangeSource::Programmatic);
            return None;
        }

        if let InputEvent::PointerDown { point, .. } = event {
            let hit = tree.hit_test(surface, *point).unwrap_or(surface);
            if tree.input_route_policy_for_seat(surface, seat, hit) == InputRoutePolicy::EngineOnly
            {
                return None;
            }
        }

        let consumed = match event {
            InputEvent::Cancel { device, .. } => {
                Self::disarm_and_cancel(runtime, tree, id, target, device.source());
                true
            }
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } if stroke.key == KeyCode::Escape => {
                Self::disarm_and_cancel(runtime, tree, id, target, ChangeSource::Keyboard);
                true
            }
            InputEvent::KeyDown { stroke, .. }
                if stroke.key.is_modifier()
                    || stroke.key == KeyCode::Unidentified && stroke.physical_key.is_none() =>
            {
                true
            }
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } => {
                let chord = format_key_chord(stroke, allow_modifiers);
                Self::commit_binding(
                    runtime,
                    tree,
                    store,
                    id,
                    target,
                    chord,
                    ChangeSource::Keyboard,
                );
                true
            }
            InputEvent::KeyDown { repeat: true, .. } | InputEvent::KeyUp { .. } => {
                // Swallow auto-repeats and key-up from the activation key while armed so they never leak.
                true
            }
            InputEvent::PointerDown {
                id: pointer,
                button,
                ..
            } => {
                let label = format_pointer_button(*button);
                Self::commit_binding(runtime, tree, store, id, target, label, pointer.source());
                true
            }
            InputEvent::GamepadButton {
                button,
                pressed: true,
                repeat: false,
                ..
            } if button.is_gamepad() => {
                let label = format_gamepad_button(button);
                Self::commit_binding(
                    runtime,
                    tree,
                    store,
                    id,
                    target,
                    label,
                    ChangeSource::Gamepad,
                );
                true
            }
            InputEvent::GamepadButton { button, .. } if button.is_gamepad() => true,
            InputEvent::GamepadAxis {
                axis: axis @ (GamepadAxis::L2 | GamepadAxis::R2),
                value,
                ..
            } if *value >= 0.5 => {
                let label = SmolStr::new_inline(match axis {
                    GamepadAxis::L2 => "Gamepad(L2)",
                    GamepadAxis::R2 => "Gamepad(R2)",
                    _ => unreachable!(),
                });
                Self::commit_binding(
                    runtime,
                    tree,
                    store,
                    id,
                    target,
                    label,
                    ChangeSource::Gamepad,
                );
                true
            }
            InputEvent::Navigate {
                direction, device, ..
            } => {
                let label = format_nav_binding(*direction);
                Self::commit_binding(runtime, tree, store, id, target, label, device.source());
                true
            }
            _ => false,
        };
        if !consumed {
            return None;
        }
        runtime.settle_logical_focus(tree);
        Some(InputResponse {
            consumed: true,
            target: Some(target),
            seat,
            verdict: InputRoutingVerdict::ControlDefault,
            ..Default::default()
        })
    }

    fn armed_state(runtime: &BaseRuntime, id: ControlId) -> Option<(NodeId, ArmedCapture)> {
        let control = runtime.controls.get(id)?;
        let Behavior::InputCapture(capture) = &control.behavior else {
            return None;
        };
        let armed = capture.armed?;
        let target = control.part(TRIGGER).unwrap_or(control.root);
        Some((target, armed))
    }

    fn disarm(runtime: &mut BaseRuntime, id: ControlId) -> Option<ArmedCapture> {
        let Behavior::InputCapture(capture) = &mut runtime.controls.get_mut(id)?.behavior else {
            return None;
        };
        let armed = capture.armed.take()?;
        if runtime.armed_captures.get(&armed.key()) == Some(&id) {
            runtime.armed_captures.remove(&armed.key());
        }
        Some(armed)
    }

    fn disarm_and_cancel(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        id: ControlId,
        target: NodeId,
        source: ChangeSource,
    ) {
        let Some(armed) = Self::disarm(runtime, id) else {
            return;
        };
        let _ = runtime.emit_control_action(
            tree,
            id,
            EditOrigin {
                target,
                surface: armed.surface,
                seat: armed.seat(),
                source,
            },
            "cancel",
            None,
        );
        runtime.project(tree, id);
    }

    fn commit_binding(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        target: NodeId,
        binding: SmolStr,
        source: ChangeSource,
    ) {
        let Some(armed) = Self::disarm(runtime, id) else {
            return;
        };
        let _ = runtime.handle_with_reason(
            tree,
            store,
            armed.surface,
            ControlInput {
                target,
                source,
                seat: armed.seat(),
                event: ControlEvent::Commit(UiValue::Str(binding.as_str().into())),
            },
            ChangeReason::TriggerToggle,
        );
        runtime.project(tree, id);
    }

    fn arm(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        id: ControlId,
        surface: NodeId,
        seat: SeatId,
    ) -> bool {
        let Some((trigger, writable)) = runtime.controls.get(id).map(|control| {
            (
                control.part(TRIGGER).unwrap_or(control.root),
                control.writable(),
            )
        }) else {
            return false;
        };
        if !writable
            || !capture_route_allowed(tree, surface, seat, trigger)
            || !tree.can_interact_for_seat(surface, seat, trigger, Interaction::Edit)
        {
            return false;
        }
        let Some(trigger_occupant) = tree.occupant_id(trigger) else {
            return false;
        };
        let key = (surface, seat);
        if let Some(previous) = runtime.armed_captures.remove(&key)
            && previous != id
            && let Some((prev_target, prev_armed)) = Self::armed_state(runtime, previous)
            && prev_armed.key() == key
        {
            Self::disarm_and_cancel(
                runtime,
                tree,
                previous,
                prev_target,
                ChangeSource::Programmatic,
            );
        }
        if let Some((prev_target, prev_armed)) = Self::armed_state(runtime, id)
            && prev_armed.key() != key
        {
            Self::disarm_and_cancel(runtime, tree, id, prev_target, ChangeSource::Programmatic);
        }
        let _ = tree.set_focus_for_seat(surface, seat, trigger);
        let Some(control) = runtime.controls.get_mut(id) else {
            return false;
        };
        let Behavior::InputCapture(capture) = &mut control.behavior else {
            return false;
        };
        capture.armed = Some(ArmedCapture {
            surface,
            seat_stamp: tree.seat_stamp(seat),
            trigger: trigger_occupant,
        });
        runtime.armed_captures.insert(key, id);
        runtime.project(tree, id);
        true
    }

    pub(in crate::runtime) fn arm_semantic(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        id: ControlId,
        surface: NodeId,
        seat: SeatId,
    ) -> bool {
        Self::arm(runtime, tree, id, surface, seat)
    }

    pub(in crate::runtime) fn route(
        runtime: &mut BaseRuntime,
        id: ControlId,
        input: &mut RoutedInput<'_>,
    ) -> bool {
        if input.cleanup_only {
            return false;
        }
        let arm_trigger = match input.event {
            InputEvent::Confirm { .. } => true,
            InputEvent::GamepadButton {
                button: KeyCode::GamepadSouth,
                pressed: true,
                repeat: false,
                ..
            } => input
                .tree
                .input_activation()
                .is_some_and(|target| within(input.tree, target, runtime.controls[id].root)),
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } if matches!(
                stroke.key,
                KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space
            ) && !stroke.modifiers.shortcut() =>
            {
                true
            }
            InputEvent::PointerUp {
                button: PointerButton::Primary,
                ..
            } => {
                let control = &runtime.controls[id];
                let trigger = control.part(TRIGGER);
                input.tree.input_activation().is_some_and(|target| {
                    trigger.is_some_and(|node| within(input.tree, target, node))
                        || target == control.root
                })
            }
            _ => false,
        };
        if !arm_trigger {
            return false;
        }
        let seat = input.seat;
        let surface = input.surface;
        Self::arm(runtime, input.tree, id, surface, seat)
    }

    pub(crate) fn advance(runtime: &mut BaseRuntime, tree: &mut UiTree) {
        let retired: SmallVec<[_; 4]> = runtime
            .armed_captures
            .values()
            .filter_map(|&id| {
                let (target, armed) = Self::armed_state(runtime, id)?;
                let control = &runtime.controls[id];
                (!control.writable() || !armed.is_live(tree, target, control.root))
                    .then_some((id, target))
            })
            .collect();
        for (id, target) in retired {
            Self::disarm_and_cancel(runtime, tree, id, target, ChangeSource::Programmatic);
        }
    }
}

fn capture_route_allowed(tree: &UiTree, surface: NodeId, seat: SeatId, target: NodeId) -> bool {
    tree.interaction_root(target) == surface
        && tree.window_has_focus(surface)
        && tree.input_route_policy_for_seat(surface, seat, target) != InputRoutePolicy::EngineOnly
}

fn format_key_chord(stroke: &fret_core::input::KeyStroke, allow_modifiers: bool) -> SmolStr {
    let modifiers = stroke.modifiers;
    let key = &stroke.key;
    let mut out = String::new();
    if allow_modifiers {
        if modifiers.ctrl {
            out.push_str("Ctrl+");
        }
        if modifiers.alt {
            out.push_str("Alt+");
        }
        if modifiers.shift {
            out.push_str("Shift+");
        }
        if modifiers.meta {
            out.push_str("Meta+");
        }
    }
    match key {
        KeyCode::Character(ch) => {
            out.push_str("Key(");
            out.push_str(&ch.to_uppercase());
            out.push(')');
        }
        KeyCode::Unidentified => {
            if let Some(key) = stroke.physical_key {
                out.push_str(&format!("PhysicalKey({})", key.0));
            }
        }
        KeyCode::Space => out.push_str("Space"),
        KeyCode::Enter => out.push_str("Enter"),
        KeyCode::Tab => out.push_str("Tab"),
        KeyCode::Backspace => out.push_str("Backspace"),
        KeyCode::Delete => out.push_str("Delete"),
        KeyCode::Home => out.push_str("Home"),
        KeyCode::End => out.push_str("End"),
        KeyCode::PageUp => out.push_str("PageUp"),
        KeyCode::PageDown => out.push_str("PageDown"),
        KeyCode::Arrow(dir) => out.push_str(format_nav_binding(*dir).as_str()),
        other => out.push_str(&format!("{other:?}")),
    }
    SmolStr::new(out)
}

fn format_gamepad_button(button: &KeyCode) -> SmolStr {
    SmolStr::new_inline(match button {
        KeyCode::GamepadSouth => "Gamepad(South)",
        KeyCode::GamepadEast => "Gamepad(East)",
        KeyCode::GamepadWest => "Gamepad(West)",
        KeyCode::GamepadNorth => "Gamepad(North)",
        KeyCode::GamepadL1 => "Gamepad(L1)",
        KeyCode::GamepadR1 => "Gamepad(R1)",
        KeyCode::GamepadL2 => "Gamepad(L2)",
        KeyCode::GamepadR2 => "Gamepad(R2)",
        KeyCode::GamepadStart => "Gamepad(Start)",
        KeyCode::GamepadSelect => "Gamepad(Select)",
        KeyCode::GamepadL3 => "Gamepad(L3)",
        KeyCode::GamepadR3 => "Gamepad(R3)",
        _ => "Gamepad(Button)",
    })
}

fn format_pointer_button(button: PointerButton) -> SmolStr {
    SmolStr::new_inline(match button {
        PointerButton::Primary => "Mouse(Primary)",
        PointerButton::Secondary => "Mouse(Secondary)",
        PointerButton::Middle => "Mouse(Middle)",
        _ => "Mouse(Other)",
    })
}

fn format_nav_binding(direction: NavDirection) -> SmolStr {
    SmolStr::new_inline(match direction {
        NavDirection::Up => "Nav(Up)",
        NavDirection::Down => "Nav(Down)",
        NavDirection::Left => "Nav(Left)",
        NavDirection::Right => "Nav(Right)",
        NavDirection::UpLeft => "Nav(UpLeft)",
        NavDirection::UpRight => "Nav(UpRight)",
        NavDirection::DownLeft => "Nav(DownLeft)",
        NavDirection::DownRight => "Nav(DownRight)",
    })
}

impl BaseRuntime {
    /// Reports whether an `input_capture` control is currently armed and waiting for a binding.
    pub fn input_capture_is_armed(&self, id: ControlId) -> bool {
        matches!(
            self.controls.get(id).map(|c| &c.behavior),
            Some(Behavior::InputCapture(capture)) if capture.is_armed()
        )
    }
}
