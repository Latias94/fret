//! Headless keybind & gamepad rebind capture controller.
//!
//! Arms on activation, intercepts the next key chord, mouse button, or gamepad input before
//! normal UI/menu routing can consume or leak it, and cancels cleanly on Escape/Cancel/blur.

use std::time::Duration;

use fret_core::{
    ChangeReason, ChangeSource, FocusMode, InputEvent, Modifiers, NodeId, PseudoState as P, SeatId,
    UiTree,
    input::{ControlKeys, GamepadAxis, KeyCode, NavDirection, PointerButton},
    semantics::SemanticsRole as R,
};
use fret_data::{
    DataStore, UiValue,
    schema::{PropSpec, PropType},
};
use smol_str::SmolStr;

use crate::{
    BaseRuntime, ControlEvent, ControlId, ControlInput, ControlKind, ControlPartSpec,
    ControlPortSpec, ControlProjector, ControlSpec, ControlState, EditOrigin, PartCardinality,
    PartId, PortKind,
    controls::Behavior,
    projector::Projection,
    registry::{TRIGGER, action_port, project, schema_parts, value_ports},
    runtime::RoutedInput,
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
    seat: SeatId,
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

    /// Pre-dispatch intercept: if any `InputCapture` is armed on `(surface, seat)`, capture or cancel
    /// immediately before menus, back stacks, or focus navigation can observe or leak the input.
    pub(in crate::runtime) fn intercept_armed(
        runtime: &mut BaseRuntime,
        input: &mut RoutedInput<'_>,
    ) -> bool {
        let seat = input.event.seat();
        let surface = input.surface;
        let armed_id = runtime.controls.iter().find_map(|(id, control)| {
            let Behavior::InputCapture(capture) = &control.behavior else {
                return None;
            };
            let armed = capture.armed?;
            let matches_blur = matches!(input.event, InputEvent::WindowFocus(false));
            (armed.surface == surface && (armed.seat == seat || matches_blur)).then_some(id)
        });
        let Some(id) = armed_id else {
            return false;
        };
        let (allow_modifiers, armed) = match &runtime.controls[id].behavior {
            Behavior::InputCapture(capture) => (capture.allow_modifiers, capture.armed),
            _ => return false,
        };
        let Some(armed) = armed else {
            return false;
        };
        let target = runtime.controls[id]
            .part(TRIGGER)
            .unwrap_or(runtime.controls[id].root);

        match input.event {
            InputEvent::WindowFocus(false) => {
                Self::disarm_and_cancel(
                    runtime,
                    input.tree,
                    id,
                    target,
                    armed,
                    ChangeSource::Programmatic,
                );
                false
            }
            InputEvent::Cancel { device, .. } => {
                Self::disarm_and_cancel(runtime, input.tree, id, target, armed, device.source());
                true
            }
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } if stroke.key == KeyCode::Escape => {
                Self::disarm_and_cancel(
                    runtime,
                    input.tree,
                    id,
                    target,
                    armed,
                    ChangeSource::Keyboard,
                );
                true
            }
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } => {
                let chord = format_key_chord(&stroke.key, stroke.modifiers, allow_modifiers);
                Self::commit_binding(
                    runtime,
                    input.tree,
                    input.store,
                    id,
                    target,
                    armed,
                    chord,
                    ChangeSource::Keyboard,
                    ChangeReason::TriggerToggle,
                );
                true
            }
            InputEvent::KeyUp { .. } => {
                // Swallow key-up from the activation key while armed.
                true
            }
            InputEvent::PointerDown {
                id: pointer,
                button,
                ..
            } => {
                let label = format_pointer_button(*button);
                Self::commit_binding(
                    runtime,
                    input.tree,
                    input.store,
                    id,
                    target,
                    armed,
                    label,
                    pointer.source(),
                    ChangeReason::TriggerToggle,
                );
                true
            }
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
                    input.tree,
                    input.store,
                    id,
                    target,
                    armed,
                    label,
                    ChangeSource::Gamepad,
                    ChangeReason::TriggerToggle,
                );
                true
            }
            InputEvent::Navigate {
                direction, device, ..
            } => {
                let label = format_nav_binding(*direction);
                Self::commit_binding(
                    runtime,
                    input.tree,
                    input.store,
                    id,
                    target,
                    armed,
                    label,
                    device.source(),
                    ChangeReason::TriggerToggle,
                );
                true
            }
            _ => false,
        }
    }

    fn disarm_and_cancel(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        id: ControlId,
        target: NodeId,
        armed: ArmedCapture,
        source: ChangeSource,
    ) {
        if let Behavior::InputCapture(capture) = &mut runtime.controls[id].behavior {
            capture.armed = None;
        }
        let _ = runtime.emit_control_action(
            tree,
            id,
            EditOrigin {
                target,
                surface: armed.surface,
                seat: armed.seat,
                source,
            },
            "cancel",
            None,
        );
        runtime.project(tree, id);
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_binding(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        store: &mut DataStore,
        id: ControlId,
        target: NodeId,
        armed: ArmedCapture,
        binding: SmolStr,
        source: ChangeSource,
        reason: ChangeReason,
    ) {
        if let Behavior::InputCapture(capture) = &mut runtime.controls[id].behavior {
            capture.armed = None;
        }
        let _ = runtime.handle_with_reason(
            tree,
            store,
            armed.surface,
            ControlInput {
                target,
                source,
                seat: armed.seat,
                event: ControlEvent::Commit(UiValue::Str(binding.as_str().into())),
            },
            reason,
        );
        runtime.project(tree, id);
    }

    pub(in crate::runtime) fn arm_semantic(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        id: ControlId,
        surface: NodeId,
        seat: SeatId,
    ) -> bool {
        let Some(control) = runtime.controls.get(id) else {
            return false;
        };
        let trigger = control.part(TRIGGER).unwrap_or(control.root);
        let _ = tree.set_focus_for_seat(surface, seat, trigger);
        if let Behavior::InputCapture(capture) = &mut runtime.controls[id].behavior {
            capture.armed = Some(ArmedCapture { surface, seat });
        } else {
            return false;
        }
        runtime.project(tree, id);
        true
    }

    pub(in crate::runtime) fn route(
        runtime: &mut BaseRuntime,
        id: ControlId,
        input: &mut RoutedInput<'_>,
    ) -> bool {
        let arm_trigger = match input.event {
            InputEvent::Confirm { .. } => true,
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } if matches!(stroke.key, KeyCode::Enter | KeyCode::Space)
                && !stroke.modifiers.shortcut() =>
            {
                true
            }
            InputEvent::PointerUp {
                button: PointerButton::Primary,
                ..
            } => {
                let trigger = runtime.controls[id].part(TRIGGER);
                input.target.is_some_and(|target| {
                    trigger == Some(target) || target == runtime.controls[id].root
                })
            }
            _ => false,
        };
        if !arm_trigger {
            return false;
        }
        let seat = input.event.seat();
        let surface = input.surface;
        let trigger = runtime.controls[id]
            .part(TRIGGER)
            .unwrap_or(runtime.controls[id].root);
        let _ = input.tree.set_focus_for_seat(surface, seat, trigger);
        if let Behavior::InputCapture(capture) = &mut runtime.controls[id].behavior {
            capture.armed = Some(ArmedCapture { surface, seat });
        }
        runtime.project(input.tree, id);
        true
    }

    pub(crate) fn advance(
        _runtime: &mut BaseRuntime,
        _tree: &mut UiTree,
        _store: &mut DataStore,
        _id: ControlId,
        _elapsed: Duration,
    ) {
    }
}

fn format_key_chord(key: &KeyCode, modifiers: Modifiers, allow_modifiers: bool) -> SmolStr {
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
