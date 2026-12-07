use std::f32::consts::TAU;

use fret_core::input::{GestureSpec, PointerLockCursor};

use super::*;

impl Menus {
    pub(super) fn radial_target(
        &self,
        tree: &UiTree,
        control: &ControlState,
        surface: NodeId,
        seat: SeatId,
    ) -> Option<NodeId> {
        let aim = self
            .aims
            .iter()
            .find(|aim| (aim.surface, aim.seat) == (surface, seat))?;
        (tree.semantics_id(aim.node) == aim.identity
            && control.part_key(aim.node) == Some(aim.key.as_str())
            && tree.can_interact_for_seat(surface, seat, aim.node, Interaction::Activate))
        .then_some(aim.node)
    }

    fn aim_sector(
        &self,
        tree: &UiTree,
        control: &ControlState,
        surface: NodeId,
        seat: SeatId,
        vector: [f32; 2],
        deadzone: f32,
    ) -> Option<NodeId> {
        let items = control.parts.iter().filter(|part| part.owner.part == ITEM);
        let previous = self.radial_target(tree, control, surface, seat);
        let previous = previous.and_then(|node| items.clone().position(|part| part.node == node));
        let index = radial_index(
            vector[1].atan2(vector[0]),
            self.start_angle,
            vector[0].hypot(vector[1]),
            deadzone,
            items.clone().count(),
            previous,
        )?;
        Some(items.into_iter().nth(index)?.node)
    }

    fn set_radial_target(&mut self, surface: NodeId, seat: SeatId, target: Option<RadialAim>) {
        self.aims
            .retain(|aim| (aim.surface, aim.seat) != (surface, seat));
        self.aims.extend(target);
    }
}

impl BaseRuntime {
    pub(super) fn route_radial(&mut self, input: &mut RoutedInput<'_>) -> Option<bool> {
        let contact = input.pointer_contact();
        let released = match *input.event {
            InputEvent::PointerUp {
                id,
                button: PointerButton::Primary,
                ..
            } if !input.cleanup_only => input
                .capture_before
                .filter(|capture| capture.id == id && input.target == Some(capture.target)),
            _ => None,
        };
        let mut lost = SmallVec::<[_; 2]>::new();
        self.radials.retain(|&(device, pointer), id| {
            let keep = self.controls.get(*id).is_some_and(|control| {
                (contact == Some((device, pointer))
                    && released.is_some_and(|capture| capture.target == control.root))
                    || input
                        .tree
                        .pointer_capture_for_device(device, pointer)
                        .is_some_and(|capture| capture.target == control.root)
            });
            if !keep {
                lost.push(((device, pointer), *id));
            }
            keep
        });
        let lost_current = lost.iter().any(|(lost, _)| Some(*lost) == contact);
        for (lost, id) in lost {
            if let Some(control) = self.controls.get_mut(id)
                && let Behavior::Menus(menu) = &mut control.behavior
                && let Some((owner, surface)) = menu.pointer
                && owner == lost
            {
                menu.pointer = None;
                self.clear_radial_aim(input.tree, id, surface, SeatId::PRIMARY);
            }
        }
        match *input.event {
            InputEvent::Cancel { seat, .. } => {
                return self
                    .clear_radial_surface(input.tree, input.surface, Some(seat))
                    .then_some(true);
            }
            InputEvent::WindowFocus(false) => {
                self.clear_radial_surface(input.tree, input.surface, None);
                return None;
            }
            _ if lost_current => return Some(true),
            _ if input.cleanup_only
                && !matches!(
                    input.event,
                    InputEvent::PointerCancel { .. } | InputEvent::PointerLeave { .. }
                ) =>
            {
                return None;
            }
            _ => {}
        }
        let Some(contact @ (device, pointer)) = contact else {
            if let Some((id, _)) = input.before.and_then(|node| self.target(input.tree, node))
                && self.controls[id].spec.kind == ControlKind::RadialMenu
            {
                let seat = input.event.seat();
                if input.key() == Some(KeyCode::Escape) {
                    self.clear_radial_aim(input.tree, id, input.surface, seat);
                    return Some(true);
                }
                if let Some(KeyCode::Arrow(direction)) = input.key()
                    && input.tree.input_control_key().is_some()
                {
                    let vector = match direction {
                        NavDirection::Left => [-1.0, 0.0],
                        NavDirection::Right => [1.0, 0.0],
                        NavDirection::Up => [0.0, -1.0],
                        NavDirection::Down => [0.0, 1.0],
                        NavDirection::UpLeft => [-1.0, -1.0],
                        NavDirection::UpRight => [1.0, -1.0],
                        NavDirection::DownLeft => [-1.0, 1.0],
                        NavDirection::DownRight => [1.0, 1.0],
                    };
                    self.aim_radial_menu(input.tree, input.surface, seat, id, vector, 0.0);
                    return Some(true);
                }
            }
            return None;
        };
        let id = self.radials.get(&contact).copied().or_else(|| {
            let (id, _) = self.target(input.tree, input.target?)?;
            (self.controls.get(id)?.spec.kind == ControlKind::RadialMenu).then_some(id)
        })?;
        let control = self.controls.get(id)?;
        let Behavior::Menus(menu) = &control.behavior else {
            return None;
        };
        let root = control.root;
        let surface = input.surface;
        let seat = input.event.seat();
        let release = matches!(
            input.event,
            InputEvent::PointerUp {
                button: PointerButton::Primary,
                ..
            }
        );
        if menu
            .pointer
            .is_some_and(|(_, owner_surface)| owner_surface != surface)
        {
            return None;
        }
        let session = Some((contact, surface));
        let point = match input.event {
            InputEvent::PointerDown {
                button: PointerButton::Primary,
                point,
                ..
            } if menu.pointer.is_none() => {
                let capture = PointerCapture {
                    id: pointer,
                    target: root,
                    button: PointerButton::Primary,
                    pointer_lock: false,
                    cancel_on_escape: true,
                };
                if menu.confirm_radius.is_some() {
                    let gesture = input.tree.pointer_gesture_for_device(
                        surface,
                        device,
                        pointer,
                        capture.button,
                    )?;
                    let candidate = self
                        .register_control_gesture(
                            input.tree,
                            gesture,
                            id,
                            root,
                            GestureSpec::FreeDrag { slop: 0.0 },
                            true,
                        )
                        .ok()?;
                    if !input.tree.capture_gesture_edit_pointer(
                        gesture,
                        candidate,
                        capture,
                        PointerLockCursor::Visible,
                    ) {
                        input.tree.cancel_gesture_candidate(gesture, candidate);
                        return None;
                    }
                } else if !input.tree.capture_controller_edit_pointer_for_device(
                    device,
                    capture,
                    PointerLockCursor::Visible,
                ) {
                    return None;
                }
                if let Behavior::Menus(menu) = &mut self.controls[id].behavior {
                    menu.pointer = session;
                }
                self.radials.insert(contact, id);
                Some(*point)
            }
            InputEvent::PointerMove { point, .. } if menu.pointer == session => Some(*point),
            InputEvent::PointerUp {
                button: PointerButton::Primary,
                point,
                ..
            } if menu.pointer == session => Some(*point),
            InputEvent::PointerCancel { .. } | InputEvent::PointerLeave { .. }
                if menu.pointer == session =>
            {
                None
            }
            _ => return None,
        };
        let control = &self.controls[id];
        let Behavior::Menus(menu) = &control.behavior else {
            return None;
        };
        let vector = point.and_then(|point| {
            let bounds = input.tree.bounds(root)?;
            let point = input.tree.layout_point(root, point).unwrap_or(point);
            Some([
                point[0] - (bounds.x + bounds.width * 0.5),
                point[1] - (bounds.y + bounds.height * 0.5),
            ])
        });
        let sector_at = |filter: Option<&HitFilter<'_>>| {
            std::iter::successors(input.tree.hit_test_with(surface, point?, filter), |&node| {
                input.tree.parent(node)
            })
            .take_while(|&node| node != root)
            .find(|node| control.keys.contains_key(node))
        };
        let explicit = release.then(|| sector_at(input.hit_filter)).flatten();
        let filtered_sector = release
            && input.hit_filter.is_some()
            && explicit.is_none()
            && sector_at(None).is_some();
        let chosen = explicit
            .or_else(|| {
                if filtered_sector {
                    return None;
                }
                vector.and_then(|vector| {
                    menu.aim_sector(input.tree, control, surface, seat, vector, menu.deadzone)
                })
            })
            .filter(|&target| {
                (!release
                    || point.is_some_and(|point| {
                        release_allows_target(input.tree, point, target, input.hit_filter)
                    }))
                    && input.tree.can_interact_for_seat(
                        surface,
                        seat,
                        target,
                        Interaction::Activate,
                    )
            });
        let confirmed = input.physical_pointer
            && matches!(input.event, InputEvent::PointerMove { .. })
            && menu
                .confirm_radius
                .zip(vector)
                .is_some_and(|(radius, [x, y])| x.hypot(y) > radius)
            && input
                .tree
                .pointer_gesture_for_device(surface, device, pointer, PointerButton::Primary)
                .and_then(|gesture| input.tree.gesture_arena().sequence(gesture))
                .is_some_and(|sequence| sequence.max_excursion > 0.0)
            && chosen.is_some_and(|target| {
                point.is_some_and(|point| {
                    release_allows_target(input.tree, point, target, input.hit_filter)
                }) && input
                    .tree
                    .can_interact_for_seat(surface, seat, target, Interaction::Edit)
            })
            && control.writable()
            && !control.port.is_secret(input.store);
        let terminal = release || confirmed;
        let active = chosen
            .filter(|_| !terminal)
            .and_then(|node| radial_aim(input.tree, &control.keys, surface, seat, node));
        if (terminal || point.is_none())
            && let Behavior::Menus(menu) = &mut self.controls[id].behavior
        {
            menu.pointer = None;
            self.radials.remove(&contact);
            let _ = input
                .tree
                .release_pointer_capture_for_device(device, pointer, root);
        }
        self.set_radial_aim(input.tree, id, surface, seat, active);
        if terminal && let Some(target) = chosen {
            let _ = self.activate_menus(
                input.tree,
                input.store,
                input.surface,
                id,
                target,
                seat,
                pointer.source(),
                false,
            );
        }
        Some(true)
    }

    /// Updates a radial menu from a caller-supplied stick direction and magnitude.
    #[allow(clippy::too_many_arguments)]
    pub fn aim_radial_menu(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: SeatId,
        id: ControlId,
        direction: [f32; 2],
        deadzone: f32,
    ) -> Option<NodeId> {
        if self.owner.is_none_or(|owner| owner.0 != tree.id()) {
            return None;
        }
        let control = self.controls.get(id)?;
        let Behavior::Menus(menu) = &control.behavior else {
            return None;
        };
        if menu.kind != ControlKind::RadialMenu
            || !tree.can_interact_for_seat(surface, seat, control.root, Interaction::Activate)
        {
            return None;
        }
        let active = menu
            .aim_sector(tree, control, surface, seat, direction, deadzone.max(0.0))
            .filter(|&node| tree.can_interact_for_seat(surface, seat, node, Interaction::Activate));
        let aim = active.and_then(|node| radial_aim(tree, &control.keys, surface, seat, node));
        self.set_radial_aim(tree, id, surface, seat, aim);
        active
    }

    /// Clears one seat's aim without affecting another seat's selection.
    pub fn clear_radial_aim(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        surface: NodeId,
        seat: SeatId,
    ) {
        self.set_radial_aim(tree, id, surface, seat, None);
    }

    /// Clears all seats' aims on this radial menu's surface.
    pub fn clear_radial_aims(&mut self, tree: &mut UiTree, id: ControlId, surface: NodeId) {
        let seats: SmallVec<[_; 2]> = self
            .controls
            .get(id)
            .into_iter()
            .flat_map(|control| match &control.behavior {
                Behavior::Menus(menu) => menu.aims.as_slice(),
                _ => &[],
            })
            .filter_map(|aim| (aim.surface == surface).then_some(aim.seat))
            .collect();
        for seat in seats {
            self.clear_radial_aim(tree, id, surface, seat);
        }
    }

    fn clear_radial_surface(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        seat: Option<SeatId>,
    ) -> bool {
        let keys: SmallVec<[_; 2]> = self
            .radial_aims
            .keys()
            .copied()
            .filter(|&(root, owner)| root == surface && seat.is_none_or(|seat| seat == owner))
            .collect();
        for &key @ (_, seat) in &keys {
            for id in self.radial_aims.remove(&key).unwrap_or_default() {
                self.clear_radial_aim(tree, id, surface, seat);
            }
        }
        !keys.is_empty()
    }

    fn set_radial_aim(
        &mut self,
        tree: &mut UiTree,
        id: ControlId,
        surface: NodeId,
        seat: SeatId,
        aim: Option<RadialAim>,
    ) {
        if self.owner.is_some_and(|owner| owner.0 == tree.id())
            && let Some(control) = self.controls.get_mut(id)
            && let Behavior::Menus(menu) = &mut control.behavior
        {
            let key = (surface, seat);
            if aim.is_some() {
                let active = self.radial_aims.entry(key).or_default();
                if !active.contains(&id) {
                    active.push(id);
                }
            } else if let Some(active) = self.radial_aims.get_mut(&key) {
                active.retain(|owner| *owner != id);
                if active.is_empty() {
                    self.radial_aims.remove(&key);
                }
            }
            menu.set_radial_target(surface, seat, aim);
            self.project(tree, id);
        }
    }
}

#[derive(Debug)]
pub(super) struct RadialAim {
    pub(super) surface: NodeId,
    pub(super) seat: SeatId,
    node: NodeId,
    identity: u64,
    key: SmolStr,
}

fn radial_aim(
    tree: &UiTree,
    keys: &rustc_hash::FxHashMap<NodeId, SmolStr>,
    surface: NodeId,
    seat: SeatId,
    node: NodeId,
) -> Option<RadialAim> {
    Some(RadialAim {
        surface,
        seat,
        node,
        identity: tree.semantics_id(node),
        key: keys.get(&node)?.clone(),
    })
}

fn radial_index(
    angle: f32,
    start: f32,
    distance: f32,
    deadzone: f32,
    count: usize,
    previous: Option<usize>,
) -> Option<usize> {
    if count == 0 || distance <= deadzone || !distance.is_finite() || !angle.is_finite() {
        return None;
    }
    let width = TAU / count as f32;
    let angle = (angle - start).rem_euclid(TAU);
    let hysteresis = 4.0_f32.to_radians().min(width * 0.25);
    if let Some(previous) = previous {
        let offset = (angle - previous as f32 * width).abs();
        if offset.min(TAU - offset) <= width * 0.5 + hysteresis {
            return Some(previous);
        }
    }
    Some(((angle / width + 0.5).floor() as usize) % count)
}
