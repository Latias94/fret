use super::{
    CueTrigger, CursorIcon, HitFilter, HoverKey, InputDeviceId, InputPath, PointerId,
    PointerPosition, take_by,
};
use crate::EventKind;
use crate::{NodeId, PseudoState, SeatId, UiTree, behaviors::Interaction};

/// Resolves a cursor in the same untransformed, top-left-relative coordinates as [`HitFilter`].
pub type CursorResolver<'a> = dyn Fn(NodeId, [f32; 2]) -> Option<CursorIcon> + 'a;

macro_rules! cursor_names {
    ($($name:literal => $icon:ident),+ $(,)?) => {
        impl CursorIcon {
            /// Cursor names accepted by the authored UI grammar. `auto` clears the override.
            pub const AUTHORED_NAMES: &'static [&'static str] = &["auto", $($name),+];

            /// Resolves an authored cursor name.
            pub fn from_name(name: &str) -> Option<Self> {
                Some(match name {
                    $($name => Self::$icon,)+
                    _ => return None,
                })
            }
        }
    };
}

cursor_names! {
    "default" => Default,
    "none" => None,
    "pointer" => Pointer,
    "text" => Text,
    "crosshair" => Crosshair,
    "grab" => Grab,
    "grabbing" => Grabbing,
    "ew-resize" => EwResize,
    "ns-resize" => NsResize,
    "nesw-resize" => NeswResize,
    "nwse-resize" => NwseResize,
    "col-resize" => ColResize,
    "row-resize" => RowResize,
    "nw-resize" => NwResize,
    "ne-resize" => NeResize,
    "sw-resize" => SwResize,
    "se-resize" => SeResize,
    "n-resize" => NResize,
    "s-resize" => SResize,
    "e-resize" => EResize,
    "w-resize" => WResize,
    "move" => Move,
    "not-allowed" => NotAllowed,
    "wait" => Wait,
    "progress" => Progress,
    "help" => Help,
    "cell" => Cell,
    "alias" => Alias,
    "copy" => Copy,
    "no-drop" => NoDrop,
    "context-menu" => ContextMenu,
    "all-scroll" => AllScroll,
    "zoom-in" => ZoomIn,
    "zoom-out" => ZoomOut,
}

impl PointerPosition {
    pub(super) fn key(self) -> HoverKey {
        HoverKey {
            root: self.root,
            device: self.device,
            id: self.id,
        }
    }
}

impl UiTree {
    pub(crate) fn set_cursor(&mut self, id: NodeId, cursor: Option<CursorIcon>) {
        if self.kind(id).is_some() && self.styles.set_interaction_cursor(id, cursor) {
            self.invalidate_pointer_geometry();
        }
    }

    /// Current cursor for a pointer after dispatch or synthetic hover reconciliation.
    pub fn cursor_icon(&self, id: PointerId) -> CursorIcon {
        self.cursor_icon_with(id, None)
    }

    /// Resolves the current cursor without another hit test or a retained callback.
    /// The resolver runs before each eligible node's retained cursor, starting at the hit target.
    /// During pointer lock it queries the capture target alone, with `Grabbing` as the fallback.
    pub fn cursor_icon_with(
        &self,
        id: PointerId,
        resolver: Option<&CursorResolver<'_>>,
    ) -> CursorIcon {
        let position = self.input.pointer_positions.iter().rfind(|p| p.id == id);
        let device = position.map_or(InputDeviceId::DEFAULT, |position| position.device);
        self.pointer_cursor(device, id, position, resolver)
    }

    /// Resolves the cursor using only the indicated physical pointer's position and capture.
    pub fn cursor_icon_for_device(&self, device: InputDeviceId, id: PointerId) -> CursorIcon {
        let position = self
            .input
            .pointer_positions
            .iter()
            .find(|p| p.id == id && p.device == device);
        self.pointer_cursor(device, id, position, None)
    }

    pub(crate) fn invalidate_pointer_geometry(&mut self) {
        self.input.hover_dirty = true;
    }

    pub(crate) fn pointer_surfaces(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.input
            .pointer_positions
            .iter()
            .map(|pointer| pointer.root)
    }

    /// Whether geometry changes need to be reflected in the stored pointer hits.
    pub fn has_pending_pointer_hover(&self) -> bool {
        self.input.hover_dirty
    }

    /// Defers active pointer hover reconciliation across coupled layout and controller geometry
    /// passes so transient pre-sync bounds never emit phantom hover transitions.
    pub fn with_deferred_pointer_hover<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.input.hover_reconcile_defer_depth =
            self.input.hover_reconcile_defer_depth.saturating_add(1);
        let result = f(self);
        self.input.hover_reconcile_defer_depth =
            self.input.hover_reconcile_defer_depth.saturating_sub(1);
        if self.input.hover_reconcile_defer_depth == 0 {
            self.reconcile_active_pointer_hover();
        }
        result
    }

    /// Publishes pending hover, cursor, and capture changes at a frame boundary.
    pub fn reconcile_active_pointer_hover(&mut self) {
        if self.input.hover_reconcile_defer_depth > 0 || !self.has_pending_pointer_hover() {
            return;
        }
        let mut roots = smallvec::SmallVec::<[NodeId; 4]>::new();
        for root in self
            .input
            .pointer_positions
            .iter()
            .map(|p| p.root)
            .chain(self.input.root)
        {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        self.refresh_layer_placements();
        self.reconcile_pointer_state();
        if !roots.is_empty() {
            self.refresh_affines();
        }
        for root in roots {
            self.reconcile_hover_in(root, None);
        }
    }

    /// Re-hit-tests stationary pointers without dispatching movement or press events.
    pub fn reconcile_pointer_hover(&mut self, root: NodeId) {
        self.reconcile_pointer_hover_with_hit_filter(root, None);
    }

    /// Reconciles custom-shaped targets using the caller's current predicate.
    pub fn reconcile_pointer_hover_with_hit_filter(
        &mut self,
        root: NodeId,
        filter: Option<&HitFilter<'_>>,
    ) {
        self.refresh_layer_placements();
        self.reconcile_pointer_state();
        self.refresh_affines();
        self.reconcile_hover_in(root, filter);
    }

    fn reconcile_pointer_state(&mut self) {
        if self.input.hover_dirty {
            self.tooltip_hover_changed();
        }
        self.input.hover_dirty = false;
        self.cancel_unavailable_input();
    }

    fn reconcile_hover_in(&mut self, root: NodeId, filter: Option<&HitFilter<'_>>) {
        self.reconcile_file_hover(root, filter);
        for index in 0..self.input.pointer_positions.len() {
            let position = self.input.pointer_positions[index];
            if position.root != root {
                continue;
            }
            let PointerPosition {
                device, id, point, ..
            } = position;
            let key = position.key();
            let seat = self.pointer_device_seat(device);
            let capture = self
                .capture_for(device, id)
                .filter(|capture| capture.surface == root);
            if self
                .legacy_transfer_for(device, id)
                .is_some_and(|(_, transfer)| transfer.root == root)
                || capture.is_some_and(|c| c.press.is_none())
            {
                continue;
            }
            if position.filtered && filter.is_none() {
                if capture.is_some() {
                    continue;
                }
                let hit = position.hit.filter(|&hit| {
                    self.is_corridor_menu_anchor(key, hit)
                        || self.filtered_hit_still_visible(hit, point)
                            && self.can_interact_for_seat(root, seat, hit, Interaction::Pointer)
                });
                self.hover_at_for(key, point, hit);
                continue;
            }
            let hit = self.layer_hit::<false>(root, seat, point, filter).0;
            if let Some(capture) = capture.map(|capture| capture.spec)
                && self
                    .input
                    .hovers
                    .iter()
                    .any(|(pointer, path)| *pointer == key && path.contains(&capture.target))
                && hit.is_some_and(|hit| !self.is_within(hit, capture.target))
                && self
                    .layout_point(capture.target, point)
                    .zip(self.bounds(capture.target))
                    .is_some_and(|([x, y], bounds)| bounds.contains(x, y))
            {
                self.cancel_pointer_for(device, id, super::ChangeReason::CaptureLost);
            }
            if self
                .capture_for(device, id)
                .is_none_or(|capture| capture.surface != root)
            {
                let hit = self.reconcile_safe_corridor(position, hit);
                self.hover_at_for(key, point, hit);
            }
        }
    }

    pub(super) fn filtered_hit_still_visible(&self, hit: NodeId, point: [f32; 2]) -> bool {
        self.eligibility(hit).is_pointer_hittable()
            && self.is_available(hit)
            && self.bounds(hit).is_some_and(|mut bounds| {
                if let Some(&slop) = self.styles.hit_slops.get(hit) {
                    let slop = self.resolve_hit_slop(hit, slop, bounds);
                    bounds.x -= slop.left;
                    bounds.y -= slop.top;
                    bounds.width += slop.left + slop.right;
                    bounds.height += slop.top + slop.bottom;
                }
                self.visible_rect(hit, bounds)
                    .is_some_and(|visible| visible.contains(point[0], point[1]))
            })
    }

    pub(super) fn remember_pointer(&mut self, key: HoverKey, point: [f32; 2], filtered: bool) {
        let HoverKey { root, device, id } = key;
        if matches!(id, PointerId::Touch(_)) || !point.into_iter().all(f32::is_finite) {
            return;
        }
        let value = PointerPosition {
            root,
            id,
            device,
            point,
            filtered,
            hit: None,
            corridor: None,
        };
        let value = if let Some(index) = self
            .input
            .pointer_positions
            .iter()
            .position(|p| p.device == device && p.id == id)
        {
            let previous = self.input.pointer_positions.remove(index);
            let same_surface = previous.root == root;
            let corridor = if same_surface {
                previous.corridor
            } else {
                None
            };
            let hit = previous.hit.filter(|_| {
                same_surface && previous.point == point && previous.filtered == filtered
            });
            if !same_surface {
                self.update_hover(previous.key(), InputPath::new(), [0.0; 2]);
            }
            PointerPosition {
                hit,
                corridor,
                ..value
            }
        } else {
            value
        };
        self.input.pointer_positions.push(value);
    }

    pub(super) fn command_pointer_position(
        &self,
        root: NodeId,
        seat: SeatId,
    ) -> Option<&PointerPosition> {
        self.input.pointer_positions.iter().rfind(|pointer| {
            pointer.root == root && self.pointer_device_seat(pointer.device) == seat
        })
    }

    pub(super) fn command_pointer_target(
        &self,
        root: NodeId,
        seat: SeatId,
        filter: Option<&HitFilter<'_>>,
    ) -> Option<NodeId> {
        let pointer = self.command_pointer_position(root, seat)?;
        if pointer.filtered && filter.is_none() {
            return None;
        }
        self.hit_test_with(root, pointer.point, filter)
            .filter(|&target| {
                self.input_route_policy_for_seat(root, seat, target)
                    .allows_ui()
                    && self.can_interact_for_seat(root, seat, target, Interaction::Pointer)
                    && self.can_interact_for_seat(root, seat, target, Interaction::Restore)
            })
    }

    pub(super) fn forget_pointer_in_for_device(
        &mut self,
        root: NodeId,
        device: InputDeviceId,
        id: PointerId,
    ) {
        let key = HoverKey { root, device, id };
        let positions = self.input.pointer_positions.len();
        self.input.pointer_positions.retain(|p| p.key() != key);
        if self.input.pointer_positions.len() != positions {
            self.tooltip_hover_changed();
        }
        self.update_hover(key, InputPath::new(), [0.0; 2]);
    }

    pub(super) fn forget_pointer_in(&mut self, root: NodeId, id: PointerId) {
        self.forget_pointer_in_for_device(root, InputDeviceId::DEFAULT, id);
    }

    pub(super) fn hover_at(
        &mut self,
        root: NodeId,
        id: PointerId,
        point: [f32; 2],
        hit: Option<NodeId>,
    ) {
        self.hover_at_for(
            HoverKey {
                root,
                device: InputDeviceId::DEFAULT,
                id,
            },
            point,
            hit,
        );
    }

    pub(super) fn hover_at_for(&mut self, key: HoverKey, point: [f32; 2], hit: Option<NodeId>) {
        let HoverKey { root, id, device } = key;
        let seat = self.pointer_device_seat(device);
        let hit = hit.filter(|&hit| {
            self.input_route_policy_for_seat(root, seat, hit)
                .allows_ui()
        });
        if let Some(position) = self
            .input
            .pointer_positions
            .iter_mut()
            .find(|p| p.key() == key)
        {
            position.hit = hit;
        }
        let target = hit.filter(|&hit| {
            self.pointer_hover_eligible_for_device(device, id)
                && (self.can_interact_for_seat(root, seat, hit, Interaction::Pointer)
                    || self.is_corridor_menu_anchor(key, hit))
        });
        let mut path = std::mem::take(&mut self.input.hover_path);
        path.clear();
        if let Some(target) = target {
            self.route(root, target, &mut path);
            self.stop_pointer_bubble(&mut path);
        }
        self.update_hover(key, path, point);
    }

    /// Returns whether this device may currently drive pointer hover and hover-driven controls.
    pub fn pointer_hover_eligible(&self, id: PointerId) -> bool {
        self.pointer_hover_eligible_for_device(InputDeviceId::DEFAULT, id)
    }

    /// Reports whether the pointer's modality matches the seat's active modality and supports hover.
    pub fn pointer_hover_eligible_for_device(&self, device: InputDeviceId, id: PointerId) -> bool {
        !matches!(id, PointerId::Touch(_))
            && self.active_input_device_for_seat(self.pointer_device_seat(device)) == id.device()
    }

    /// Reports whether an eligible pointer with this ID has the target on its hover route.
    pub fn pointer_hovers(&self, id: PointerId, target: NodeId) -> bool {
        self.input.hovers.iter().any(|(pointer, path)| {
            pointer.id == id
                && self.pointer_hover_eligible_for_device(pointer.device, id)
                && path.contains(&target)
        })
    }

    /// Whether this physical pointer is hovering the target.
    pub fn pointer_hovers_for_device(
        &self,
        device: InputDeviceId,
        id: PointerId,
        target: NodeId,
    ) -> bool {
        self.pointer_hover_eligible_for_device(device, id)
            && self.input.hovers.iter().any(|(pointer, path)| {
                pointer.device == device && pointer.id == id && path.contains(&target)
            })
    }

    /// Returns the latest accepted hover hit, including disabled targets and corridor anchors.
    /// Dispatch and hover reconciliation update this hit after scrolling or layout changes.
    pub fn pointer_hit_in(&self, root: NodeId, id: PointerId) -> Option<NodeId> {
        self.input
            .pointer_positions
            .iter()
            .rfind(|position| position.root == root && position.id == id)?
            .hit
    }

    /// Returns the accepted hover hit for one physical pointer on this surface.
    pub fn pointer_hit_in_for_device(
        &self,
        root: NodeId,
        device: InputDeviceId,
        id: PointerId,
    ) -> Option<NodeId> {
        let key = HoverKey { root, device, id };
        self.input
            .pointer_positions
            .iter()
            .find(|position| position.key() == key)?
            .hit
    }

    pub(crate) fn hovered_trigger(
        &self,
        root: NodeId,
        accepts: impl Fn(NodeId) -> bool,
    ) -> Option<(InputDeviceId, PointerId, NodeId, [f32; 2])> {
        self.input
            .pointer_positions
            .iter()
            .rev()
            .filter(|p| p.root == root)
            .find_map(|p| {
                let (_, path) = self
                    .input
                    .hovers
                    .iter()
                    .find(|(pointer, _)| *pointer == p.key())?;
                let id = path.iter().copied().find(|&id| accepts(id))?;
                Some((p.device, p.id, id, p.point))
            })
    }

    pub(crate) fn pointer_hits_layer(&self, root: NodeId, id: PointerId, layer: NodeId) -> bool {
        self.input.pointer_positions.iter().any(|p| {
            p.root == root && p.id == id && p.hit.is_some_and(|hit| self.is_within(hit, layer))
        })
    }
    fn pointer_cursor(
        &self,
        device: InputDeviceId,
        id: PointerId,
        position: Option<&PointerPosition>,
        resolver: Option<&CursorResolver<'_>>,
    ) -> CursorIcon {
        use CursorIcon::{Crosshair, Default, Grabbing, Pointer, Text};
        if self.legacy_transfer_for(device, id).is_some() {
            return Grabbing;
        }
        let resolve = |node, point| {
            resolver.and_then(|resolver| resolver(node, self.world_space(node)?.unproject(point)?))
        };
        if let Some(capture) = self
            .capture_for(device, id)
            .filter(|capture| capture.spec.pointer_lock)
        {
            let target = capture.spec.target;
            if !self.capture_available(capture) {
                return Grabbing;
            }
            return position
                .filter(|position| position.root == capture.surface)
                .and_then(|position| resolve(target, position.point))
                .or_else(|| self.styles.authored_cursor(target))
                .or_else(|| self.styles.cursor(target))
                .unwrap_or(Grabbing);
        }
        let Some(&PointerPosition {
            root, hit, point, ..
        }) = position
        else {
            return Default;
        };
        let Some(target) = hit.filter(|&id| self.eligibility(id).is_cursor_visible()) else {
            return Default;
        };
        if !self.can_interact_for_seat(
            root,
            self.pointer_device_seat(device),
            target,
            Interaction::Pointer,
        ) {
            let mut path = self.routed_ancestors(root, target);
            return if path.any(|id| self.locally_disabled(id)) {
                self.routed_ancestors(root, target)
                    .find_map(|id| self.styles.authored_cursor(id))
                    .unwrap_or_default()
            } else {
                Default
            };
        }
        self.routed_ancestors(root, target)
            .find_map(|id| resolve(id, point).or_else(|| self.styles.cursor(id)))
            .unwrap_or_else(|| {
                if self.is_text_input(target)
                    || self.is_text_editing(target)
                    || self.is_text_selectable(target)
                {
                    Text
                } else if self.interactive_viewport(target) {
                    Crosshair
                } else if self.routed_ancestors(root, target).any(|id| {
                    self.has_node_event(id, &EventKind::Click)
                        || self.has_node_event(id, &EventKind::DoubleClick)
                }) {
                    Pointer
                } else {
                    Default
                }
            })
    }

    pub(crate) fn clear_hovers(&mut self, root: Option<NodeId>) {
        while let Some(id) = self
            .input
            .hovers
            .iter()
            .find(|(key, path)| root.is_none_or(|root| key.root == root || path.contains(&root)))
            .map(|(id, _)| *id)
        {
            self.update_hover(id, InputPath::new(), [0.0; 2]);
        }
    }

    pub(super) fn clear_engine_only_hovers(&mut self) {
        while let Some(key) = self.input.hovers.iter().find_map(|(key, path)| {
            let target = *path.first()?;
            let seat = self.pointer_device_seat(key.device);
            (!self
                .input_route_policy_for_seat(key.root, seat, target)
                .allows_ui())
            .then_some(*key)
        }) {
            let point = self.pointer_point_for(key).unwrap_or_default();
            self.hover_at_for(key, point, None);
        }
    }

    pub(super) fn clear_seat_pointer_hovers(&mut self, seat: SeatId) {
        let seats = &self.input.pointer_seats;
        for position in &mut self.input.pointer_positions {
            if seats.get(&position.device).copied().unwrap_or_default() == seat {
                position.corridor = None;
            }
        }
        while let Some(key) = self
            .input
            .hovers
            .iter()
            .find_map(|(key, _)| (self.pointer_device_seat(key.device) == seat).then_some(*key))
        {
            self.update_hover(key, InputPath::new(), [0.0; 2]);
        }
    }

    pub(super) fn clear_pointer_device_hover(&mut self, device: InputDeviceId) {
        while let Some(key) = self
            .input
            .hovers
            .iter()
            .find_map(|(key, _)| (key.device == device).then_some(*key))
        {
            self.update_hover(key, InputPath::new(), [0.0; 2]);
        }
        self.input
            .pointer_positions
            .retain(|position| position.device != device);
    }

    fn update_hover(&mut self, key: HoverKey, path: InputPath, point: [f32; 2]) {
        let source = key.id.source();
        let seat = self.pointer_device_seat(key.device);
        let old = take_by(&mut self.input.hovers, |(pointer, _)| *pointer == key)
            .map_or_else(InputPath::new, |(_, path)| path);
        if old != path {
            self.move_layer_activity(old.first().copied(), path.first().copied());
            self.tooltip_hover_changed();
            for &node in &old {
                if !path.contains(&node)
                    && !self
                        .input
                        .hovers
                        .iter()
                        .any(|(_, other)| other.contains(&node))
                {
                    self.set_pseudo_state(node, PseudoState::HOVERED, false);
                    let _ = self.trigger_for_seat(node, &EventKind::PointerLeave, source, seat);
                }
            }
            for &node in &path {
                if !self.pseudo_state(node).contains(PseudoState::HOVERED) {
                    self.set_pseudo_state(node, PseudoState::HOVERED, true);
                    let _ = self.trigger_for_seat(node, &EventKind::PointerEnter, source, seat);
                    let _ = self.emit_cue(node, CueTrigger::Hover, source, seat, point);
                }
            }
        }
        if !path.is_empty() {
            self.input.hovers.push((key, path));
        }
        self.input.hover_path = old;
    }
}
