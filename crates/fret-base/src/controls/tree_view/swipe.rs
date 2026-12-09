use fret_core::{
    PointerId,
    input::{DragAxis, GestureSpec},
};

use crate::{controls::pointer_lease::PointerLease, runtime::input::pointer_segment_crossing};

use super::*;

#[derive(Debug)]
pub(super) struct RowSwipe {
    lease: PointerLease,
    slot: SlotToken,
    checked: bool,
    last: [f32; 2],
    // Use business keys so a row that comes back into the window stays visited.
    visited: SmallVec<[RowKey; 4]>,
}

impl RowSwipe {
    pub(super) fn is_current(&self, tree: &UiTree, pool: &VirtualRowPool<RowKey>) -> bool {
        self.lease.is_live(tree)
            && pool.accepts_slot_token_in(tree, self.slot)
            && self.lease.has_capture(tree)
    }
}

impl TreeView {
    pub(super) fn toggle_target(
        &self,
        tree: &UiTree,
        surface: NodeId,
        seat: SeatId,
        key: &RowKey,
    ) -> Option<NodeId> {
        self.model.focus_index(key)?;
        let toggle = self.rows.as_ref()?.bound_parts(tree, key)?.toggle?;
        (tree.can_interact_for_seat(surface, seat, toggle, Interaction::Edit)
            && !tree.semantic_flags(toggle).contains(SemanticsFlags::SECRET))
        .then_some(toggle)
    }

    fn visit_swipe_rows(
        &mut self,
        input: &RoutedInput<'_>,
    ) -> Option<SmallVec<[(f32, RowKey, NodeId); 4]>> {
        let swipe = self.rows.as_mut()?.swipe.as_mut()?;
        let arena = input.tree.gesture_arena();
        let gesture = swipe.lease.gesture?;
        let point = arena.sequence(gesture)?.last;
        let from = std::mem::replace(&mut swipe.last, point);
        let [_, vertical] = arena.last_sample(gesture)?.local_delta()?;
        if !input.physical_pointer || from == point || vertical == 0.0 {
            return None;
        }
        let parent = self.model.get(swipe.visited.first()?)?.parent;
        let rows = self.rows.as_ref()?;
        let swipe = rows.swipe.as_ref()?;
        let viewport = input.tree.visual_bounds(rows.host.viewport)?;
        let mut crossed = SmallVec::<[_; 4]>::new();
        for (key, parts) in &rows.live {
            if swipe.visited.contains(key)
                || self
                    .model
                    .get(key)
                    .is_none_or(|entry| entry.parent != parent)
            {
                continue;
            }
            if let Some(bounds) = input
                .tree
                .visual_bounds(parts.item)
                .and_then(|bounds| bounds.intersection(viewport))
                && let Some((entry, sample)) = pointer_segment_crossing(bounds, from, point)
                && let Some(hit) = input
                    .tree
                    .hit_test_with(input.surface, sample, input.hit_filter)
                && within(input.tree, hit, parts.item)
                && let Some(target) =
                    self.toggle_target(input.tree, input.surface, swipe.lease.seat(), key)
            {
                crossed.push((entry, key.clone(), target));
            }
        }
        crossed.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let swipe = self.rows.as_mut()?.swipe.as_mut()?;
        swipe
            .visited
            .extend(crossed.iter().map(|(_, key, _)| key.clone()));
        Some(crossed)
    }
}

impl Rows {
    pub(super) fn retire_swipe(&mut self, tree: &mut UiTree) {
        if let Some(swipe) = self.swipe.take() {
            swipe.lease.release(tree);
        }
    }
}

impl BaseRuntime {
    pub(super) fn begin_tree_swipe(
        &mut self,
        input: &mut RoutedInput<'_>,
        id: ControlId,
        node: NodeId,
        pointer: PointerId,
        key: &RowKey,
    ) -> Option<()> {
        let view = self.tree_view(id)?;
        let surface = input.surface;
        let seat = input.seat;
        if !view.swipe_toggle
            || !input.physical_pointer
            || self.part_owner(node).map(|owner| owner.part) != Some(TOGGLE)
            || view.toggle_target(input.tree, surface, seat, key) != Some(node)
            || self.control_action_route(id, node, "toggle").is_none()
        {
            return None;
        }
        let rows = view.rows.as_ref()?;
        if rows
            .swipe
            .as_ref()
            .is_some_and(|swipe| swipe.is_current(input.tree, &rows.pool))
        {
            return None;
        }
        let mut lease = PointerLease::new(input.tree, input.pointer_route(), node)?;
        let slot = rows.pool.slot_token(key)?;
        let gesture = lease.gesture?;
        let last = input.tree.gesture_arena().sequence(gesture)?.last;
        let candidate = self
            .register_control_gesture(
                input.tree,
                gesture,
                id,
                node,
                GestureSpec::AxisDrag {
                    axis: DragAxis::Vertical,
                    slop: 0.0,
                },
                true,
            )
            .ok()?;
        if !lease.claim(input.tree, Some(candidate)) {
            lease.cancel_candidate(input.tree, candidate);
            return None;
        }
        let checked = !input.tree.pseudo_state(node).contains(PseudoState::CHECKED);
        let rows = self.tree_view_mut(id)?.rows.as_mut()?;
        rows.retire_swipe(input.tree);
        rows.swipe = Some(RowSwipe {
            lease,
            slot,
            checked,
            last,
            visited: std::iter::once(key.clone()).collect(),
        });
        self.emit_tree_toggle(
            input.tree,
            id,
            EditOrigin {
                target: node,
                surface,
                seat,
                source: pointer.source(),
            },
            key,
            checked,
        );
        Some(())
    }

    pub(super) fn route_tree_swipe(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let surface = input.surface;
        let pointer = match *input.event {
            InputEvent::PointerMove { id, .. }
            | InputEvent::PointerCancel { id }
            | InputEvent::PointerLeave { id }
            | InputEvent::PointerUp {
                id,
                button: PointerButton::Primary,
                ..
            } => id,
            InputEvent::WindowFocus(false) => {
                self.cancel_tree_swipes(input);
                return false;
            }
            InputEvent::Cancel { .. } => return self.cancel_tree_swipes(input),
            InputEvent::KeyDown { ref stroke, .. }
                if stroke.key == KeyCode::Escape
                    && !stroke.modifiers.shortcut()
                    && !input.composing =>
            {
                return self.cancel_tree_swipes(input);
            }
            _ => return false,
        };
        let Some(capture) = input.capture_before.filter(|capture| capture.id == pointer) else {
            return false;
        };
        let Some(owner) = self
            .part_owner(capture.target)
            .filter(|owner| owner.part == TOGGLE)
        else {
            return false;
        };
        let id = owner.control;
        let Some(view) = self.tree_view_mut(id) else {
            return false;
        };
        let Some(rows) = &mut view.rows else {
            return false;
        };
        let Some(swipe) = rows.swipe.as_ref().filter(|swipe| {
            swipe.lease.matches_input(input.pointer_route())
                && swipe.lease.owner.node == capture.target
        }) else {
            return false;
        };
        match *input.event {
            InputEvent::PointerMove { .. }
                if !input.cleanup_only && swipe.is_current(input.tree, &rows.pool) => {}
            _ => {
                rows.retire_swipe(input.tree);
                return true;
            }
        }
        let checked = swipe.checked;
        let seat = swipe.lease.seat();
        let Some(crossed) = view.visit_swipe_rows(input) else {
            return true;
        };
        for (_, key, target) in crossed {
            self.emit_tree_toggle(
                input.tree,
                id,
                EditOrigin {
                    target,
                    surface,
                    seat,
                    source: pointer.source(),
                },
                &key,
                checked,
            );
        }
        true
    }

    fn cancel_tree_swipes(&mut self, input: &mut RoutedInput<'_>) -> bool {
        let mut cancelled = false;
        for &id in &self.tree_views {
            if let Behavior::TreeView(view) = &mut self.controls[id].behavior
                && let Some(rows) = &mut view.rows
                && rows
                    .swipe
                    .as_ref()
                    .is_some_and(|swipe| swipe.lease.matches_cancel(input.pointer_route()))
            {
                rows.retire_swipe(input.tree);
                cancelled = true;
            }
        }
        cancelled
    }

    pub(super) fn emit_tree_toggle(
        &self,
        tree: &mut UiTree,
        id: ControlId,
        origin: EditOrigin,
        key: &RowKey,
        checked: bool,
    ) -> Option<EditKey> {
        let payload = UiValue::Object(Arc::new(
            [
                ("key".into(), key.to_value()),
                ("checked".into(), UiValue::Bool(checked)),
            ]
            .into(),
        ));
        self.emit_control_action(tree, id, origin, "toggle", Some(payload))
    }
}
