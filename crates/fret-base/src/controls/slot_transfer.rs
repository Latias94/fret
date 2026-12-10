//! Unified inventory/hotbar `slot_transfer` controller supporting mouse drag-drop and
//! gamepad/keyboard pick-move-swap-cancel in a single headless state machine.

use std::sync::Arc;

use fret_core::{
    ChangeSource, EventKind, FocusMode, InputEvent, InputRoutePolicy, NodeId, OccupantId,
    PseudoState as P, SeatId, SeatStamp, TransactionId, UiTree,
    behaviors::Interaction,
    input::{AuthoredEventInput, ControlKeys, KeyCode, NavDirection, PointerButton},
    semantics::SemanticsRole as R,
};
use fret_data::{
    UiValue,
    schema::{PropSpec, PropType},
};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use smol_str::SmolStr;

use crate::{
    BaseRuntime, ControlId, ControlKind, ControlPartSpec, ControlProjector, ControlSpec,
    ControlState, EditOrigin, PartCardinality, PartId, RowKey,
    controls::{Behavior, pointer_lease::PointerLease},
    logical_axis::{inline_step, is_rtl},
    projector::Projection,
    registry::{action_port, project, schema_parts},
    runtime::RoutedInput,
};

const SLOT: PartId = PartId("slot");
const PARTS: [ControlPartSpec; 1] = [ControlPartSpec::new(SLOT.0, PartCardinality::ZeroOrMore)];
const ROOT_OUTPUTS: &[&str] = &[
    "data-state",
    "data-transfer-active",
    "data-preview-rejected",
    "data-drop-rejected",
];
const SLOT_OUTPUTS: &[&str] = &[
    "data-picked",
    "data-drop-target",
    "data-preview-rejected",
    "data-drop-rejected",
];

pub(crate) const SPEC: ControlSpec = ControlSpec {
    parts: &PARTS,
    schema_parts: &schema_parts(PARTS),
    ports: &[
        action_port("transfer"),
        action_port("pickup"),
        action_port("preview"),
        action_port("cancel"),
    ],
    keyed_parts: &[SLOT],
    properties: &[
        PropSpec::new("enabled", PropType::Bool),
        PropSpec::new("wrap", PropType::Bool),
        PropSpec::new("preview-rejected", PropType::Bool),
        PropSpec::new("drop-rejected", PropType::Bool),
    ],
    projections: &[
        project(None, R::Group, P::empty(), ROOT_OUTPUTS),
        project(Some(SLOT), R::Button, P::empty(), SLOT_OUTPUTS),
    ],
    visual_outputs: ROOT_OUTPUTS,
    metadata: crate::spec::TagMetadata::RESETTABLE,
    ..ControlSpec::leaf("slot_transfer", ControlKind::SlotTransfer)
};

#[derive(Debug, PartialEq, Eq)]
struct SlotOccupant {
    identity: OccupantId,
    key: RowKey,
}

impl SlotOccupant {
    fn node(&self) -> NodeId {
        self.identity.node
    }

    fn is_current(&self, tree: &UiTree, keys: &FxHashMap<NodeId, RowKey>, root: NodeId) -> bool {
        self.identity.is_live_in(tree)
            && keys.get(&self.node()) == Some(&self.key)
            && tree.interaction_mount_live(self.node())
            && super::within(tree, self.node(), root)
    }
}

fn transfer_payload(from: &RowKey, to: &RowKey) -> UiValue {
    UiValue::Object(Arc::new(
        [
            (SmolStr::new_inline("from"), from.to_value()),
            (SmolStr::new_inline("to"), to.to_value()),
        ]
        .into(),
    ))
}

#[derive(Debug)]
struct ActivePick {
    surface: NodeId,
    seat_stamp: SeatStamp,
    source: SlotOccupant,
    drag: Option<PointerLease>,
    hovered: Option<SlotOccupant>,
}

impl ActivePick {
    fn seat(&self) -> SeatId {
        self.seat_stamp.seat
    }

    fn owns_pointer(&self, input: &RoutedInput<'_>) -> bool {
        self.drag
            .is_some_and(|drag| drag.matches_input(input.pointer_route()))
    }

    fn drag_is_eligible(&self, tree: &UiTree) -> bool {
        self.drag.is_none_or(|drag| {
            drag.is_pointer_live(tree)
                && tree.input_route_policy_for_seat(self.surface, self.seat(), self.source.node())
                    != InputRoutePolicy::EngineOnly
        })
    }

    fn drag_is_live(&self, tree: &UiTree) -> bool {
        self.drag_is_eligible(tree) && self.drag.is_none_or(|drag| drag.has_capture(tree))
    }

    fn emit_cancel(self, tree: &mut UiTree, control: &ControlState, source: ChangeSource) {
        // A retired source cannot originate a mounted event for its previous occupant.
        let origin = match &control.behavior {
            Behavior::SlotTransfer(st) if self.source.is_current(tree, &st.keys, control.root) => {
                self.source.node()
            }
            _ => control.root,
        };
        let Some((owner, route)) = [origin, control.root]
            .into_iter()
            .find_map(|node| Some((node, *control.actions.get(&("cancel", node))?)))
        else {
            return;
        };
        let seat = self.seat();
        let command_context = std::iter::successors(Some(origin), |&node| tree.parent(node))
            .find_map(|node| tree.layer_command_context(node, seat).cloned());
        route.dispatch(
            tree,
            owner,
            origin,
            &EventKind::named("cancel"),
            AuthoredEventInput {
                payload: Some(self.source.key.to_value()),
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
    preview_rejected: bool,
    drop_rejected: bool,
    active: Option<ActivePick>,
    pub(super) keys: FxHashMap<NodeId, RowKey>,
}

impl Default for SlotTransfer {
    fn default() -> Self {
        Self {
            enabled: true,
            wrap: true,
            preview_rejected: false,
            drop_rejected: false,
            active: None,
            keys: FxHashMap::default(),
        }
    }
}

impl SlotTransfer {
    pub(crate) fn configure(&mut self, prop: impl Fn(&str) -> UiValue) {
        self.enabled = prop("enabled").as_bool().unwrap_or(true);
        self.wrap = prop("wrap").as_bool().unwrap_or(true);
        self.preview_rejected = prop("preview-rejected").as_bool().unwrap_or(false);
        self.drop_rejected = prop("drop-rejected").as_bool().unwrap_or(false);
    }

    pub(super) fn reset(&mut self) {
        self.active = None;
    }

    pub(super) fn reconcile(control: &mut ControlState, tree: &mut UiTree) {
        let Behavior::SlotTransfer(st) = &mut control.behavior else {
            return;
        };
        let enabled = st.enabled;
        let keys = &st.keys;
        let root = control.root;
        if let Some(pick) = st.active.take_if(|pick| {
            !enabled || !pick.source.is_current(tree, keys, root) || !pick.drag_is_live(tree)
        }) {
            pick.emit_cancel(tree, control, ChangeSource::Programmatic);
        }
    }

    pub(crate) fn default_value(&self) -> UiValue {
        UiValue::Null
    }

    pub(crate) fn accepts(&self, value: &UiValue) -> bool {
        matches!(value, UiValue::Null)
    }

    fn drop_allowed(&self) -> bool {
        !self.preview_rejected && !self.drop_rejected
    }

    fn project_rejection(&self, projection: &mut Projection) {
        if self.preview_rejected {
            projection.attr("data-preview-rejected", "true");
        }
        if self.drop_rejected {
            projection.attr("data-drop-rejected", "true");
        }
    }

    pub(crate) fn project(
        &self,
        projector: &ControlProjector,
        tree: &mut UiTree,
        control: &ControlState,
    ) {
        let active = self.active.as_ref().filter(|pick| {
            pick.source.is_current(tree, &self.keys, control.root) && pick.drag_is_live(tree)
        });
        let drop_target = active
            .and_then(|pick| pick.hovered.as_ref())
            .filter(|slot| slot.is_current(tree, &self.keys, control.root))
            .map(SlotOccupant::node);
        let mut root_proj = Projection {
            state: Some(if active.is_some() { "active" } else { "idle" }),
            ..Projection::default()
        };
        if active.is_some() {
            root_proj.attr("data-transfer-active", "true");
        }
        self.project_rejection(&mut root_proj);
        projector.project(tree, &SPEC, control.root, None, root_proj);

        for binding in &control.parts {
            if binding.owner.part != SLOT {
                continue;
            }
            let node = binding.node;
            let mut slot_proj = Projection::default();
            if active.is_some_and(|pick| pick.source.node() == node) {
                slot_proj.attr("data-picked", "true");
            }
            if drop_target == Some(node) {
                self.project_rejection(&mut slot_proj);
                if self.drop_allowed() {
                    slot_proj.attr("data-drop-target", "true");
                }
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

    fn slot_at(&self, tree: &UiTree, node: NodeId) -> Option<SlotOccupant> {
        Some(SlotOccupant {
            key: self.keys.get(&node)?.clone(),
            identity: tree.occupant_id(node)?,
        })
    }

    fn find_slot_ancestor(
        tree: &UiTree,
        control: &ControlState,
        node: NodeId,
    ) -> Option<SlotOccupant> {
        let Behavior::SlotTransfer(st) = &control.behavior else {
            return None;
        };
        std::iter::successors(Some(node), |&current| tree.parent(current))
            .take_while(|&current| current != control.root)
            .find_map(|current| st.slot_at(tree, current))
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
        runtime.picked_transfers.remove(&id);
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
            InputEvent::PointerUp {
                id,
                button: PointerButton::Primary,
                ..
            } => id.source(),
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } if stroke.key == KeyCode::Escape => ChangeSource::Keyboard,
            _ => return false,
        };
        let ids: SmallVec<[ControlId; 2]> = runtime
            .picked_transfers
            .iter()
            .copied()
            .filter(|&id| {
                matches!(
                    &runtime.controls[id].behavior,
                    Behavior::SlotTransfer(st) if st.active.as_ref().is_some_and(|pick| {
                        !input.tree.is_seat_stamp_live(pick.seat_stamp)
                            || pick.surface == input.surface && match input.event {
                                InputEvent::WindowFocus(false) => true,
                                InputEvent::PointerCancel { .. } | InputEvent::PointerUp { .. } => {
                                    pick.owns_pointer(input) && !pick.drag_is_live(input.tree)
                                }
                                _ => pick.seat() == input.seat,
                            }
                    })
                )
            })
            .collect();
        let mut cancelled = false;
        for id in ids {
            cancelled |= Self::cancel_active(runtime, input.tree, id, source);
        }
        cancelled
    }

    fn begin_pick(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        id: ControlId,
        slot: SlotOccupant,
        origin: EditOrigin,
        drag: Option<PointerLease>,
    ) {
        let Behavior::SlotTransfer(st) = &mut runtime.controls[id].behavior else {
            return;
        };
        let payload = slot.key.to_value();
        st.active = Some(ActivePick {
            surface: origin.surface,
            seat_stamp: tree.seat_stamp(origin.seat),
            source: slot,
            drag,
            hovered: None,
        });
        runtime.picked_transfers.insert(id);
        let _ = runtime.emit_control_action(tree, id, origin, "pickup", Some(payload));
        runtime.project(tree, id);
    }

    fn update_preview(
        runtime: &mut BaseRuntime,
        id: ControlId,
        input: &mut RoutedInput<'_>,
        hovered: Option<SlotOccupant>,
    ) {
        let control = &mut runtime.controls[id];
        let Behavior::SlotTransfer(st) = &mut control.behavior else {
            return;
        };
        let keys = &st.keys;
        let Some(pick) = st.active.as_mut().filter(|pick| {
            pick.surface == input.surface
                && pick.seat() == input.seat
                && (pick.drag.is_none() || pick.owns_pointer(input))
        }) else {
            return;
        };
        let hovered = hovered.filter(|slot| {
            slot.node() != pick.source.node()
                && pick.source.is_current(input.tree, keys, control.root)
        });
        if pick.hovered == hovered {
            return;
        }
        pick.hovered = hovered;
        if let Some(slot) = &pick.hovered {
            let origin = EditOrigin {
                target: slot.node(),
                surface: pick.surface,
                seat: pick.seat(),
                source: input.source(),
            };
            let payload = transfer_payload(&pick.source.key, &slot.key);
            let _ = runtime.emit_control_action(input.tree, id, origin, "preview", Some(payload));
        }
        runtime.project(input.tree, id);
    }

    fn finish_pick(
        runtime: &mut BaseRuntime,
        tree: &mut UiTree,
        id: ControlId,
        pick: ActivePick,
        destination: Option<SlotOccupant>,
        source: ChangeSource,
    ) {
        runtime.picked_transfers.remove(&id);
        let control = &runtime.controls[id];
        let destination = destination.filter(|slot| {
            slot.node() != pick.source.node()
                && tree.is_seat_stamp_live(pick.seat_stamp)
                && matches!(
                    &control.behavior,
                    Behavior::SlotTransfer(st) if st.enabled && st.drop_allowed()
                        && pick.source.is_current(tree, &st.keys, control.root)
                        && slot.is_current(tree, &st.keys, control.root)
                )
        });
        if let Some(slot) = destination {
            let _ = runtime.emit_control_action(
                tree,
                id,
                EditOrigin {
                    target: slot.node(),
                    surface: pick.surface,
                    seat: pick.seat(),
                    source,
                },
                "transfer",
                Some(transfer_payload(&pick.source.key, &slot.key)),
            );
        } else {
            pick.emit_cancel(tree, control, source);
        }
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
        if !matches!(&runtime.controls[id].behavior, Behavior::SlotTransfer(st) if st.enabled) {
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
                    Behavior::SlotTransfer(st)
                        if st.active.as_ref().is_some_and(|p| p.surface == surface && p.seat() == seat)
                );
                owns && Self::cancel_active(runtime, input.tree, id, device.source())
            }
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } if stroke.key == KeyCode::Escape => {
                let owns = matches!(
                    &runtime.controls[id].behavior,
                    Behavior::SlotTransfer(st)
                        if st.active.as_ref().is_some_and(|p| p.surface == surface && p.seat() == seat)
                );
                owns && Self::cancel_active(runtime, input.tree, id, ChangeSource::Keyboard)
            }
            InputEvent::PointerCancel { id: pointer, .. } => {
                let owns = matches!(
                    &runtime.controls[id].behavior,
                    Behavior::SlotTransfer(st) if st.active.as_ref().is_some_and(|p| p.owns_pointer(input))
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
                let Some(slot) = Self::find_slot_ancestor(input.tree, &runtime.controls[id], hit)
                else {
                    return false;
                };
                let slot_node = slot.node();
                if !Self::slot_interactive(input.tree, surface, seat, slot_node) {
                    return false;
                }
                let active_owner = match &runtime.controls[id].behavior {
                    Behavior::SlotTransfer(st) => st.active.as_ref(),
                    _ => None,
                };
                let replacing = if let Some(pick) = active_owner {
                    if (pick.surface, pick.seat()) != (surface, seat) {
                        return false;
                    }
                    if pick.drag.is_some() && pick.drag_is_live(input.tree) {
                        return false;
                    }
                    true
                } else {
                    false
                };
                let Some(drag) = PointerLease::new_pointer_with_button(
                    input.tree,
                    input.pointer_route(),
                    hit,
                    PointerButton::Primary,
                )
                .filter(|drag| {
                    drag.has_capture(input.tree)
                        && drag.gesture != input.gesture_before
                        && input
                            .tree
                            .input_route_policy_for_seat(surface, seat, slot_node)
                            != InputRoutePolicy::EngineOnly
                }) else {
                    return false;
                };
                if replacing {
                    Self::cancel_active(runtime, input.tree, id, pointer.source());
                }
                let _ = input.tree.set_focus_for_seat(surface, seat, slot_node);
                Self::begin_pick(
                    runtime,
                    input.tree,
                    id,
                    slot,
                    EditOrigin {
                        target: slot_node,
                        surface,
                        seat,
                        source: pointer.source(),
                    },
                    Some(drag),
                );
                true
            }
            InputEvent::PointerMove { point, .. } => {
                let matching_pointer = matches!(
                    &runtime.controls[id].behavior,
                    Behavior::SlotTransfer(st) if st.active.as_ref().is_some_and(|pick| {
                        pick.owns_pointer(input) && pick.drag_is_live(input.tree)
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
                    .filter(|slot| Self::slot_interactive(input.tree, surface, seat, slot.node()));
                Self::update_preview(runtime, id, input, hovered);
                true
            }
            InputEvent::PointerUp {
                id: pointer,
                button: PointerButton::Primary,
                point,
                ..
            } => {
                let active_pick = {
                    let Behavior::SlotTransfer(st) = &mut runtime.controls[id].behavior else {
                        return false;
                    };
                    st.active.take_if(|pick| pick.owns_pointer(input))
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
                    .filter(|slot| Self::slot_interactive(input.tree, surface, seat, slot.node()))
                    .filter(|_| {
                        pick.drag_is_eligible(input.tree)
                            && pick.drag.is_some_and(|drag| {
                                drag.accepts_release(
                                    input.pointer_route(),
                                    input.capture_before,
                                    drag.owner.node,
                                )
                            })
                    });
                Self::finish_pick(runtime, input.tree, id, pick, dest, pointer.source());
                true
            }
            InputEvent::Confirm { device, .. } => {
                let source = device.source();
                Self::confirm_keyboard_or_gamepad(runtime, input.tree, id, surface, seat, source)
            }
            InputEvent::GamepadButton {
                button: KeyCode::GamepadSouth,
                pressed: true,
                repeat: false,
                ..
            } if input.tree.input_activation().is_some_and(|node| {
                Self::find_slot_ancestor(input.tree, &runtime.controls[id], node).is_some()
            }) =>
            {
                Self::confirm_keyboard_or_gamepad(
                    runtime,
                    input.tree,
                    id,
                    surface,
                    seat,
                    ChangeSource::Gamepad,
                )
            }
            InputEvent::KeyDown {
                stroke,
                repeat: false,
            } if matches!(
                stroke.key,
                KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space
            ) && !stroke.modifiers.shortcut() =>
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
                Self::step_focus(runtime, id, input, *direction)
            }
            InputEvent::KeyDown { stroke, .. } => match stroke.key {
                KeyCode::Arrow(direction) => Self::step_focus(runtime, id, input, direction),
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
        let Some(slot) = Self::find_slot_ancestor(tree, &runtime.controls[id], target) else {
            return false;
        };
        let slot_node = slot.node();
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
        let Some(slot) = Self::find_slot_ancestor(tree, &runtime.controls[id], focused) else {
            return false;
        };
        let slot_node = slot.node();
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
                Some(pick) if pick.seat() != seat || pick.surface != surface => return false,
                Some(pick) if pick.drag.is_some() => return true,
                Some(_) => st.active.take(),
                None => None,
            }
        };
        if let Some(pick) = existing {
            Self::finish_pick(runtime, tree, id, pick, Some(slot), source);
            return true;
        }
        Self::begin_pick(
            runtime,
            tree,
            id,
            slot,
            EditOrigin {
                target: slot_node,
                surface,
                seat,
                source,
            },
            None,
        );
        true
    }

    fn step_focus(
        runtime: &mut BaseRuntime,
        id: ControlId,
        input: &mut RoutedInput<'_>,
        direction: NavDirection,
    ) -> bool {
        let control = &runtime.controls[id];
        let Behavior::SlotTransfer(st) = &control.behavior else {
            return false;
        };
        let slots: SmallVec<[NodeId; 8]> = control
            .parts
            .iter()
            .map(|binding| binding.node)
            .filter(|node| st.keys.contains_key(node))
            .collect();
        let surface = input.surface;
        let seat = input.seat;
        let tree = &mut *input.tree;
        let current = tree
            .focused_for_seat(seat)
            .and_then(|node| slots.iter().position(|&slot| slot == node));
        let Some(index) = current else {
            return false;
        };
        let step = match direction {
            NavDirection::Down => Some(1),
            NavDirection::Up => Some(-1),
            _ => inline_step(direction, is_rtl(tree, control.root)),
        };
        let Some(step) = step.map(isize::from) else {
            return false;
        };
        let len = slots.len() as isize;
        let mut cursor = index as isize;
        let mut next_node = None;
        for _ in 0..slots.len().saturating_sub(1) {
            cursor += step;
            if cursor < 0 || cursor >= len {
                if !st.wrap {
                    break;
                }
                cursor = cursor.rem_euclid(len);
            }
            let candidate = slots[cursor as usize];
            if tree.can_interact_for_seat(surface, seat, candidate, Interaction::Focus) {
                next_node = Some(candidate);
                break;
            }
        }
        let Some(next_node) = next_node else {
            return false;
        };
        if !tree.set_focus_for_seat(surface, seat, next_node) {
            return false;
        }
        let hovered = st.slot_at(tree, next_node);
        Self::update_preview(runtime, id, input, hovered);
        true
    }

    pub(crate) fn advance(runtime: &mut BaseRuntime, tree: &mut UiTree) {
        let mut retired = SmallVec::<[_; 4]>::new();
        runtime.picked_transfers.retain(|&id| {
            let Some(Behavior::SlotTransfer(transfer)) =
                runtime.controls.get(id).map(|control| &control.behavior)
            else {
                return false;
            };
            let Some(pick) = &transfer.active else {
                return false;
            };
            if !tree.is_seat_stamp_live(pick.seat_stamp) || !pick.drag_is_live(tree) {
                retired.push(id);
                return false;
            }
            true
        });
        for id in retired {
            Self::cancel_active(runtime, tree, id, ChangeSource::Programmatic);
        }
    }
}

impl BaseRuntime {
    /// Returns the currently picked text key of a `slot_transfer` control.
    pub fn slot_transfer_picked_key(&self, id: ControlId) -> Option<&str> {
        self.slot_transfer_picked_row_key(id)?.as_str()
    }

    /// Returns the typed key captured when a `slot_transfer` control picked its source slot.
    pub fn slot_transfer_picked_row_key(&self, id: ControlId) -> Option<&RowKey> {
        match &self.controls.get(id)?.behavior {
            Behavior::SlotTransfer(st) => st.active.as_ref().map(|pick| &pick.source.key),
            _ => None,
        }
    }
}
