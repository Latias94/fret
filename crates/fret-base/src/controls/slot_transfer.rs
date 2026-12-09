//! Unified inventory/hotbar `slot_transfer` controller supporting mouse drag-drop and
//! gamepad/keyboard pick-move-swap-cancel in a single headless state machine.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use fret_core::{
    ChangeSource, EventKind, FocusMode, InputEvent, NodeId, PseudoState as P, SeatId, SeatStamp,
    TransactionId, UiTree,
    behaviors::Interaction,
    input::{AuthoredEventInput, ControlKeys, KeyCode, NavDirection, PointerButton},
    semantics::SemanticsRole as R,
};
use fret_data::{
    DataStore, UiValue,
    schema::{PropSpec, PropType},
};
use smol_str::SmolStr;

use crate::{
    BaseRuntime, ControlId, ControlKind, ControlPartSpec, ControlProjector, ControlSpec,
    ControlState, EditOrigin, PartCardinality, PartId,
    controls::Behavior,
    projector::Projection,
    registry::{action_port, project, schema_parts},
    runtime::{PointerContact, RoutedInput, rtl},
};

const SLOT: PartId = PartId("slot");
const PARTS: [ControlPartSpec; 1] = [ControlPartSpec::new(SLOT.0, PartCardinality::ZeroOrMore)];
const ROOT_OUTPUTS: &[&str] = &["data-state", "data-transfer-active"];
const SLOT_OUTPUTS: &[&str] = &["data-picked", "data-drop-target"];

pub(crate) const SPEC: ControlSpec = ControlSpec {
    parts: &PARTS,
    schema_parts: &schema_parts(PARTS),
    ports: &[
        action_port("transfer"),
        action_port("pickup"),
        action_port("cancel"),
    ],
    keyed_parts: &[SLOT],
    properties: &[
        PropSpec::new("enabled", PropType::Bool),
        PropSpec::new("wrap", PropType::Bool),
    ],
    projections: &[
        project(None, R::Group, P::empty(), ROOT_OUTPUTS),
        project(Some(SLOT), R::Button, P::empty(), SLOT_OUTPUTS),
    ],
    visual_outputs: ROOT_OUTPUTS,
    metadata: crate::spec::TagMetadata::RESETTABLE,
    ..ControlSpec::leaf("slot_transfer", ControlKind::SlotTransfer)
};

#[derive(Debug, Clone)]
struct ActivePick {
    surface: NodeId,
    seat_stamp: SeatStamp,
    source_node: NodeId,
    source_key: SmolStr,
    contact: Option<PointerContact>,
    hover_node: Option<NodeId>,
}

impl ActivePick {
    fn seat(&self) -> SeatId {
        self.seat_stamp.seat
    }

    fn emit_cancel(self, tree: &mut UiTree, control: &ControlState, source: ChangeSource) {
        let Some((owner, route)) = [self.source_node, control.root]
            .into_iter()
            .find_map(|node| Some((node, *control.actions.get(&("cancel", node))?)))
        else {
            return;
        };
        let seat = self.seat();
        let command_context =
            std::iter::successors(Some(self.source_node), |&node| tree.parent(node))
                .find_map(|node| tree.layer_command_context(node, seat).cloned());
        route.dispatch(
            tree,
            owner,
            self.source_node,
            &EventKind::named("cancel"),
            AuthoredEventInput {
                payload: Some(UiValue::Str(self.source_key.as_str().into())),
                source_kind: source,
                seat,
                surface: tree.surface_origin(self.surface),
                tx: TransactionId::allocate(),
                point: None,
                command_context,
            },
        );
    }
}

#[derive(Debug)]
pub(crate) struct SlotTransfer {
    enabled: bool,
    wrap: bool,
    active: Option<ActivePick>,
    pending_disable_cancel: Mutex<Option<ActivePick>>,
}

impl Default for SlotTransfer {
    fn default() -> Self {
        Self {
            enabled: true,
            wrap: true,
            active: None,
            pending_disable_cancel: Mutex::new(None),
        }
    }
}

impl SlotTransfer {
    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.enabled = prop("enabled").as_bool().unwrap_or(true);
        self.wrap = prop("wrap").as_bool().unwrap_or(true);
        if !self.enabled
            && let Some(pick) = self.active.take()
        {
            // Reconciliation projects the cancellation once the action route can be dispatched.
            *self
                .pending_disable_cancel
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner) = Some(pick);
        }
    }

    pub(crate) fn default_value(&self) -> UiValue {
        UiValue::Null
    }

    pub(crate) fn accepts(&self, value: &UiValue) -> bool {
        matches!(value, UiValue::Null)
    }

    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        if !self.enabled {
            let cancelled = self
                .pending_disable_cancel
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(pick) = cancelled {
                pick.emit_cancel(tree, control, ChangeSource::Programmatic);
            }
        }
        let transfer_active = self.active.is_some();
        let mut root_proj = Projection {
            state: Some(if transfer_active { "active" } else { "idle" }),
            ..Projection::default()
        };
        if transfer_active {
            root_proj.attr("data-transfer-active", "true");
        }
        projector.project(tree, &SPEC, control.root, None, root_proj);

        for binding in &control.parts {
            if binding.owner.part != SLOT {
                continue;
            }
            let node = binding.node;
            let picked = self
                .active
                .as_ref()
                .is_some_and(|pick| pick.source_node == node);
            let drop_target = self
                .active
                .as_ref()
                .is_some_and(|pick| pick.hover_node == Some(node) && pick.source_node != node);
            let mut slot_proj = Projection::default();
            if picked {
                slot_proj.attr("data-picked", "true");
            }
            if drop_target {
                slot_proj.attr("data-drop-target", "true");
            }
            slot_proj.semantics.actions = crate::projector::activatable(self.enabled);
            projector.project(tree, &SPEC, node, Some(SLOT), slot_proj);
            tree.set_control_focus_mode(node, Some(FocusMode::All));
            tree.set_control_keys(
                node,
                ControlKeys::HORIZONTAL
                    .union(ControlKeys::VERTICAL)
                    .union(ControlKeys::SPACE)
                    .union(ControlKeys::ENTER),
            );
        }
    }

    fn slot_nodes(control: &ControlState) -> Vec<(NodeId, SmolStr)> {
        control
            .parts
            .iter()
            .filter(|binding| binding.owner.part == SLOT)
            .filter_map(|binding| {
                let key = control.part_key(binding.node)?;
                Some((binding.node, SmolStr::new(key)))
            })
            .collect()
    }

    fn find_slot_ancestor(
        tree: &UiTree,
        control: &ControlState,
        node: NodeId,
    ) -> Option<(NodeId, SmolStr)> {
        std::iter::successors(Some(node), |&current| tree.parent(current))
            .take_while(|&current| current != control.root)
            .find_map(|current| {
                control
                    .parts
                    .iter()
                    .find(|binding| binding.owner.part == SLOT && binding.node == current)
                    .and_then(|binding| {
                        Some((binding.node, SmolStr::new(control.part_key(binding.node)?)))
                    })
            })
    }

    fn cancel_active(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        id: ControlId,
        source: ChangeSource,
    ) -> bool {
        let cancelled = {
            let Behavior::SlotTransfer(st) = &mut runtime.controls[id].behavior else {
                return false;
            };
            st.active.take()
        };
        let Some(pick) = cancelled else {
            return false;
        };
        pick.emit_cancel(tree, &runtime.controls[id], source);
        runtime.project(tree, id);
        true
    }

    pub(in crate::runtime) fn cleanup(
        runtime: &mut BaseRuntime,
        input: &mut RoutedInput<'_>,
    ) -> bool {
        let source = match input.event {
            InputEvent::WindowFocus(false) => ChangeSource::Programmatic,
            InputEvent::Cancel { device, .. } => device.source(),
            InputEvent::PointerCancel { id, .. } => id.source(),
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } if stroke.key == KeyCode::Escape => ChangeSource::Keyboard,
            _ => return false,
        };
        let ids: smallvec::SmallVec<[ControlId; 2]> = runtime
            .controls
            .iter()
            .filter_map(|(id, control)| match &control.behavior {
                Behavior::SlotTransfer(st)
                    if st.active.as_ref().is_some_and(|pick| {
                        !input.tree.is_seat_stamp_live(pick.seat_stamp)
                            || pick.surface == input.surface
                                && match input.event {
                                    InputEvent::WindowFocus(false) => true,
                                    InputEvent::PointerCancel { .. } => {
                                        pick.contact.is_some()
                                            && pick.contact == input.pointer_contact()
                                    }
                                    _ => pick.seat() == input.seat,
                                }
                    }) =>
                {
                    Some(id)
                }
                _ => None,
            })
            .collect();
        let mut cancelled = false;
        for id in ids {
            cancelled |= Self::cancel_active(runtime, input.tree, id, source);
        }
        cancelled
    }

    fn commit_transfer(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        id: ControlId,
        pick: ActivePick,
        dest_node: NodeId,
        dest_key: SmolStr,
        source: ChangeSource,
    ) {
        let mut map = BTreeMap::new();
        map.insert(
            SmolStr::new_inline("from"),
            UiValue::Str(pick.source_key.as_str().into()),
        );
        map.insert(
            SmolStr::new_inline("to"),
            UiValue::Str(dest_key.as_str().into()),
        );
        let _ = runtime.emit_control_action(
            tree,
            id,
            EditOrigin {
                target: dest_node,
                surface: pick.surface,
                seat: pick.seat(),
                source,
            },
            "transfer",
            Some(UiValue::Object(Arc::new(map))),
        );
        runtime.project(tree, id);
    }

    fn slot_interactive(tree: &UiTree, surface: NodeId, seat: SeatId, node: NodeId) -> bool {
        tree.can_interact_for_seat(surface, seat, node, Interaction::Activate)
    }

    pub(in crate::runtime) fn route(
        runtime: &mut BaseRuntime,
        id: ControlId,
        input: &mut RoutedInput<'_>,
    ) -> bool {
        let (enabled, wrap) = {
            let Behavior::SlotTransfer(st) = &runtime.controls[id].behavior else {
                return false;
            };
            (st.enabled, st.wrap)
        };
        if !enabled {
            return false;
        }
        if matches!(
            &runtime.controls[id].behavior,
            Behavior::SlotTransfer(st)
                if st.active.as_ref().is_some_and(|pick| !input.tree.is_seat_stamp_live(pick.seat_stamp))
        ) {
            let _ = Self::cancel_active(runtime, input.tree, id, ChangeSource::Programmatic);
        }
        let seat = input.seat;
        let surface = input.surface;
        match input.event {
            InputEvent::WindowFocus(false) => {
                Self::cancel_active(runtime, input.tree, id, ChangeSource::Programmatic)
            }
            InputEvent::Cancel { device, .. } => {
                let owns = matches!(
                    &runtime.controls[id].behavior,
                    Behavior::SlotTransfer(st) if st.active.as_ref().is_some_and(|p| p.seat() == seat)
                );
                owns && Self::cancel_active(runtime, input.tree, id, device.source())
            }
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } if stroke.key == KeyCode::Escape => {
                let owns = matches!(
                    &runtime.controls[id].behavior,
                    Behavior::SlotTransfer(st) if st.active.as_ref().is_some_and(|p| p.seat() == seat)
                );
                owns && Self::cancel_active(runtime, input.tree, id, ChangeSource::Keyboard)
            }
            InputEvent::PointerCancel { id: pointer, .. } => {
                let owns = matches!(
                    &runtime.controls[id].behavior,
                    Behavior::SlotTransfer(st)
                        if st.active.as_ref().is_some_and(|p| {
                            p.contact.is_some() && p.contact == input.pointer_contact()
                        })
                );
                owns && Self::cancel_active(runtime, input.tree, id, pointer.source())
            }
            _ if input.cleanup_only => false,
            InputEvent::PointerDown {
                id: pointer,
                button: PointerButton::Primary,
                ..
            } => {
                let Some(hit) = input.target else {
                    return false;
                };
                let Some((slot_node, slot_key)) =
                    Self::find_slot_ancestor(input.tree, &runtime.controls[id], hit)
                else {
                    return false;
                };
                if !Self::slot_interactive(input.tree, surface, seat, slot_node) {
                    return false;
                }
                let active_seat = match &runtime.controls[id].behavior {
                    Behavior::SlotTransfer(st) => st.active.as_ref().map(ActivePick::seat),
                    _ => None,
                };
                if let Some(owner_seat) = active_seat {
                    if owner_seat != seat {
                        return false;
                    }
                    // Cancel any prior keyboard/gamepad pick owned by the same seat before starting pointer drag.
                    Self::cancel_active(runtime, input.tree, id, pointer.source());
                }
                let _ = input.tree.set_focus_for_seat(surface, seat, slot_node);
                let seat_stamp = input.tree.seat_stamp(seat);
                if let Behavior::SlotTransfer(st) = &mut runtime.controls[id].behavior {
                    st.active = Some(ActivePick {
                        surface,
                        seat_stamp,
                        source_node: slot_node,
                        source_key: slot_key.clone(),
                        contact: Some((input.pointer_device, *pointer)),
                        hover_node: Some(slot_node),
                    });
                }
                let _ = runtime.emit_control_action(
                    input.tree,
                    id,
                    EditOrigin {
                        target: slot_node,
                        surface,
                        seat,
                        source: pointer.source(),
                    },
                    "pickup",
                    Some(UiValue::Str(slot_key.as_str().into())),
                );
                runtime.project(input.tree, id);
                true
            }
            InputEvent::PointerMove { point, .. } => {
                let matching_pointer = matches!(
                    &runtime.controls[id].behavior,
                    Behavior::SlotTransfer(st)
                        if st.active.as_ref().is_some_and(|pick| {
                            pick.contact.is_some() && pick.contact == input.pointer_contact()
                        })
                );
                if !matching_pointer {
                    return false;
                }
                let hovered = input
                    .tree
                    .hit_test_with(surface, *point, input.hit_filter)
                    .and_then(|node| {
                        Self::find_slot_ancestor(input.tree, &runtime.controls[id], node)
                    })
                    .map(|(node, _)| node)
                    .filter(|&node| Self::slot_interactive(input.tree, surface, seat, node));
                let changed = if let Behavior::SlotTransfer(st) = &mut runtime.controls[id].behavior
                    && let Some(pick) = &mut st.active
                {
                    let diff = pick.hover_node != hovered;
                    pick.hover_node = hovered;
                    diff
                } else {
                    false
                };
                if changed {
                    runtime.project(input.tree, id);
                }
                true
            }
            InputEvent::PointerUp {
                id: pointer,
                button: PointerButton::Primary,
                point,
                ..
            } => {
                let contact = input.pointer_contact();
                let active_pick = {
                    let Behavior::SlotTransfer(st) = &mut runtime.controls[id].behavior else {
                        return false;
                    };
                    if st
                        .active
                        .as_ref()
                        .is_some_and(|pick| pick.contact.is_some() && pick.contact == contact)
                    {
                        st.active.take()
                    } else {
                        None
                    }
                };
                let Some(pick) = active_pick else {
                    return false;
                };
                let dest = input
                    .tree
                    .hit_test_with(surface, *point, input.hit_filter)
                    .or(input.target)
                    .and_then(|node| {
                        Self::find_slot_ancestor(input.tree, &runtime.controls[id], node)
                    })
                    .filter(|&(node, _)| Self::slot_interactive(input.tree, surface, seat, node));
                if let Some((dest_node, dest_key)) = dest
                    && dest_node != pick.source_node
                {
                    Self::commit_transfer(
                        runtime,
                        input.tree,
                        id,
                        pick,
                        dest_node,
                        dest_key,
                        pointer.source(),
                    );
                } else {
                    pick.emit_cancel(input.tree, &runtime.controls[id], pointer.source());
                    runtime.project(input.tree, id);
                }
                true
            }
            InputEvent::Confirm { device, .. } => {
                let source = device.source();
                Self::confirm_keyboard_or_gamepad(runtime, input.tree, id, surface, seat, source)
            }
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } if matches!(stroke.key, KeyCode::Enter | KeyCode::Space)
                && !stroke.modifiers.shortcut() =>
            {
                Self::confirm_keyboard_or_gamepad(
                    runtime,
                    input.tree,
                    id,
                    surface,
                    seat,
                    ChangeSource::Keyboard,
                )
            }
            InputEvent::Navigate { direction, .. } => {
                Self::step_focus(runtime, input.tree, id, surface, seat, *direction, wrap)
            }
            InputEvent::KeyDown { stroke, .. } => match stroke.key {
                KeyCode::Arrow(direction) => {
                    Self::step_focus(runtime, input.tree, id, surface, seat, direction, wrap)
                }
                _ => false,
            },
            _ => false,
        }
    }

    pub(in crate::runtime) fn activate_semantic(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        id: ControlId,
        surface: NodeId,
        target: NodeId,
        seat: SeatId,
    ) -> bool {
        let enabled = matches!(
            runtime.controls.get(id).map(|c| &c.behavior),
            Some(Behavior::SlotTransfer(st)) if st.enabled
        );
        if !enabled {
            return false;
        }
        let Some((slot_node, _)) = Self::find_slot_ancestor(tree, &runtime.controls[id], target)
        else {
            return false;
        };
        if !Self::slot_interactive(tree, surface, seat, slot_node) {
            return false;
        }
        let _ = tree.set_focus_for_seat(surface, seat, slot_node);
        Self::confirm_keyboard_or_gamepad(
            runtime,
            tree,
            id,
            surface,
            seat,
            ChangeSource::Programmatic,
        )
    }

    fn confirm_keyboard_or_gamepad(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        id: ControlId,
        surface: NodeId,
        seat: SeatId,
        source: ChangeSource,
    ) -> bool {
        let Some(focused) = tree.focused_for_seat(seat) else {
            return false;
        };
        let Some((slot_node, slot_key)) =
            Self::find_slot_ancestor(tree, &runtime.controls[id], focused)
        else {
            return false;
        };
        if !Self::slot_interactive(tree, surface, seat, slot_node) {
            return false;
        }
        if matches!(
            &runtime.controls[id].behavior,
            Behavior::SlotTransfer(st)
                if st.active.as_ref().is_some_and(|pick| !tree.is_seat_stamp_live(pick.seat_stamp))
        ) {
            let _ = Self::cancel_active(runtime, tree, id, ChangeSource::Programmatic);
        }
        let existing = {
            let Behavior::SlotTransfer(st) = &mut runtime.controls[id].behavior else {
                return false;
            };
            match st.active.as_ref() {
                Some(pick) if pick.seat() != seat => return false,
                Some(_) => st.active.take(),
                None => None,
            }
        };
        if let Some(pick) = existing {
            if pick.source_node == slot_node {
                pick.emit_cancel(tree, &runtime.controls[id], source);
                runtime.project(tree, id);
            } else {
                Self::commit_transfer(runtime, tree, id, pick, slot_node, slot_key, source);
            }
            return true;
        }
        let seat_stamp = tree.seat_stamp(seat);
        if let Behavior::SlotTransfer(st) = &mut runtime.controls[id].behavior {
            st.active = Some(ActivePick {
                surface,
                seat_stamp,
                source_node: slot_node,
                source_key: slot_key.clone(),
                contact: None,
                hover_node: Some(slot_node),
            });
        }
        let _ = runtime.emit_control_action(
            tree,
            id,
            EditOrigin {
                target: slot_node,
                surface,
                seat,
                source,
            },
            "pickup",
            Some(UiValue::Str(slot_key.as_str().into())),
        );
        runtime.project(tree, id);
        true
    }

    fn step_focus(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        id: ControlId,
        surface: NodeId,
        seat: SeatId,
        direction: NavDirection,
        wrap: bool,
    ) -> bool {
        let slots = Self::slot_nodes(&runtime.controls[id]);
        if slots.is_empty() {
            return false;
        }
        let current = tree
            .focused_for_seat(seat)
            .and_then(|node| slots.iter().position(|(slot, _)| *slot == node));
        let Some(index) = current else {
            return false;
        };
        let is_rtl = rtl(tree, runtime.controls[id].root);
        let step: isize = match direction {
            NavDirection::Down => 1,
            NavDirection::Up => -1,
            NavDirection::Right => {
                if is_rtl {
                    -1
                } else {
                    1
                }
            }
            NavDirection::Left => {
                if is_rtl {
                    1
                } else {
                    -1
                }
            }
            _ => return false,
        };
        let len = slots.len() as isize;
        let mut cursor = index as isize;
        let mut next_node = None;
        for _ in 0..slots.len().saturating_sub(1) {
            cursor += step;
            if cursor < 0 || cursor >= len {
                if !wrap {
                    break;
                }
                cursor = cursor.rem_euclid(len);
            }
            let candidate = slots[cursor as usize].0;
            if tree.can_interact_for_seat(surface, seat, candidate, Interaction::Focus) {
                next_node = Some(candidate);
                break;
            }
        }
        let Some(next_node) = next_node else {
            return false;
        };
        let _ = tree.set_focus_for_seat(surface, seat, next_node);
        if let Behavior::SlotTransfer(st) = &mut runtime.controls[id].behavior
            && let Some(pick) = &mut st.active
            && pick.seat() == seat
        {
            pick.hover_node = Some(next_node);
        }
        runtime.project(tree, id);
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

impl BaseRuntime {
    /// Returns the currently picked slot key if a `slot_transfer` control is mid-transfer.
    pub fn slot_transfer_picked_key(&self, id: ControlId) -> Option<&str> {
        match &self.controls.get(id)?.behavior {
            Behavior::SlotTransfer(st) => st.active.as_ref().map(|pick| pick.source_key.as_str()),
            _ => None,
        }
    }
}
