use smallvec::{SmallVec, smallvec};

use crate::{
    ChangeSource, NodeId, SeatId, UiTree,
    behaviors::{FocusCause, Interaction},
};

#[derive(Debug, Clone, Copy)]
pub(crate) enum LayerClose {
    Blur,
    Cancel,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Transition<'a> {
    NodeHidden(NodeId),
    NodeDisabled(NodeId),
    NodeExiting(NodeId),
    NodeReadOnly(NodeId),
    NodeReused(NodeId),
    SubtreesRecycled(&'a [NodeId]),
    SubtreeSuspended(NodeId),
    NodeReparented {
        root: NodeId,
        old_parent: Option<NodeId>,
        new_parent: Option<NodeId>,
    },
    NodeRemoved(NodeId),
    NodesRemoved(&'a [NodeId]),
    WindowBlurred {
        root: NodeId,
        source: ChangeSource,
    },
    ModalOpened {
        root: NodeId,
    },
    LayerOpened(NodeId),
    LayerClosed {
        root: NodeId,
        surface: NodeId,
        editing: LayerClose,
    },
}

impl UiTree {
    /// Cancels a reused node's interaction before its authored identity or binding changes.
    pub fn reset_interactive_state(&mut self, id: NodeId) {
        if self.kind(id).is_some() {
            self.on_lifecycle_transition(Transition::NodeReused(id));
        }
    }

    /// Closes attached layers and retires input for a suspended subtree.
    pub fn suspend_input(&mut self, root: NodeId) {
        self.on_lifecycle_transition(Transition::SubtreeSuspended(root));
    }

    /// Releases window-bound gestures while retaining logical focus and the active editor's draft.
    /// Dispatch window focus for the destination before routing its keyboard or IME input.
    pub fn suspend_input_for_window_transfer(&mut self, root: NodeId) {
        self.blur_window(root, ChangeSource::Programmatic, true);
    }

    pub(crate) fn on_lifecycle_transition(&mut self, transition: Transition<'_>) -> bool {
        match transition {
            Transition::NodeHidden(root) if self.layers.is_closed(root) => {}
            Transition::NodeHidden(root)
            | Transition::NodeDisabled(root)
            | Transition::NodeExiting(root)
            | Transition::SubtreeSuspended(root)
            | Transition::NodeRemoved(root) => {
                self.invalidate_command_scope(root);
                self.cancel_text_edits_in(root);
                let keep = matches!(transition, Transition::NodeExiting(_)).then_some(root);
                if keep.is_some() {
                    self.mark_layer_retiring(root);
                }
                self.close_layers_in(root, keep);
                if keep.is_some() {
                    self.recover_focus_where(root, |tree, id| tree.is_lexically_within(id, root));
                    self.cancel_unavailable_input();
                } else {
                    self.recover_focus(root);
                }
                self.retire_node_input(root);
            }
            Transition::NodeReadOnly(root) => {
                self.invalidate_command_scope(root);
                self.cancel_read_only_edits(root);
                self.cancel_edit_captures_in(root);
            }
            Transition::NodeReused(id) => {
                self.invalidate_command_scope(id);
                let _ = self.cancel_text_editing(id);
                self.recover_focus_where(id, |_, focused| focused == id);
                self.cancel_target_input(id, false);
                self.cancel_path_edits(id);
                if let Some(occupant) = self.occupant_id(id) {
                    self.retire_scroll_occupant(occupant);
                }
                self.invalidate_drag_registration(id);
                self.break_click_sequence_in(id);
                self.reset_scroll(id);
                self.retire_flip_occupant(id);
                self.invalidate_pointer_geometry();
            }
            Transition::SubtreesRecycled(roots) => {
                self.retire_subtrees(roots, true);
                self.retire_subtree_flips(roots);
            }
            Transition::NodesRemoved(roots) => {
                self.retire_subtrees(roots, false);
            }
            Transition::NodeReparented {
                root,
                old_parent,
                new_parent,
            } => self.reparent_with_lifecycle(root, old_parent, new_parent),
            Transition::WindowBlurred { root, source } => {
                return self.blur_window(root, source, false);
            }
            Transition::ModalOpened { root } | Transition::LayerOpened(root) => {
                self.invalidate_command_scope(root);
                self.cancel_presses_in(root);
                if !self.is_available(root) {
                    self.cancel_text_edits_in(root);
                    self.recover_focus(root);
                    self.retire_node_input(root);
                } else if matches!(transition, Transition::ModalOpened { .. }) {
                    if let Some(surface) = self.layer_surface(root) {
                        self.cancel_blocked_gestures(surface);
                        self.stop_blocked_scroll(surface);
                    }
                    self.cancel_unavailable_input();
                    if let Some(panel) = self.portal_modal_panel(root) {
                        self.clear_hovers(Some(panel));
                        self.break_click_sequence_in(panel);
                    } else if let Some(mount) = self.layer_mount(root) {
                        self.break_click_sequence_in(mount);
                    } else if let Some(surface) = self.layers.surface(root) {
                        self.break_click_sequence_in(surface);
                        self.cancel_tooltip(surface);
                    }
                }
            }
            Transition::LayerClosed {
                root,
                surface,
                editing,
            } => {
                self.invalidate_command_scope(root);
                self.clear_layer_hover_corridors(root);
                self.cancel_nav_continuations_in(root);
                self.close_layer_animation(root, surface);
                match editing {
                    LayerClose::Blur => self.blur_layer_edits(root),
                    LayerClose::Cancel => self.cancel_text_edits_in(root),
                }
                let seats: SmallVec<[_; 1]> = self
                    .focused_seats()
                    .filter_map(|(seat, id)| self.is_within(id, root).then_some(seat))
                    .collect();
                for seat in seats {
                    self.focus_in(surface, seat, None, FocusCause::Restored);
                }
                self.retire_node_input(root);
                self.tooltip_layer_closed(surface, root);
            }
        }
        false
    }

    pub(crate) fn retire_node_input(&mut self, root: NodeId) {
        self.cancel_key_chord_in_route(root);
        self.remove_subtree_input(root);
        self.break_click_sequence_in(root);
        self.cancel_surface_scroll(root);
        self.retire_tooltip_surface(root);
        self.invalidate_pointer_geometry();
    }

    fn cancel_read_only_edits(&mut self, root: NodeId) {
        if self.text_edits.is_empty() {
            return;
        }
        self.cancel_text_edits_in(root);
        let layers: SmallVec<[_; 4]> = self
            .layers
            .paint_order()
            .map(|layer| layer.root)
            .filter(|&layer| self.surface_ancestors(layer).skip(1).any(|id| id == root))
            .collect();
        for layer in layers {
            self.cancel_text_edits_in(layer);
        }
    }

    pub(crate) fn resume_read_only_edits(&mut self, root: NodeId) {
        let Some(focused) = self.focused() else {
            return;
        };
        if self.is_text_editing(focused) || !self.is_text_input(focused) {
            return;
        }
        let in_scope = self.is_within(focused, root)
            || self
                .layers
                .paint_order()
                .map(|layer| layer.root)
                .any(|layer| {
                    self.is_within(focused, layer)
                        && self.surface_ancestors(layer).skip(1).any(|id| id == root)
                });
        if in_scope {
            let surface = self.interaction_root(focused);
            let _ = self.begin_text(surface, focused);
        }
    }

    fn reparent_with_lifecycle(
        &mut self,
        root: NodeId,
        old_parent: Option<NodeId>,
        new_parent: Option<NodeId>,
    ) {
        if old_parent.is_some() {
            self.invalidate_command_scope(root);
        }
        self.cancel_key_chord_in_route(root);
        let previous = self.routed_root(root);
        let next = new_parent
            .filter(|_| !self.layers.is_layer_root(root))
            .map_or(root, |parent| self.routed_root(parent));
        let retires_sessions =
            previous != next || new_parent.is_some_and(|id| !self.is_available(id));
        if previous != next {
            self.close_reparented_layers(root);
        } else if retires_sessions {
            self.close_layers_in(root, None);
        }
        let mount_changed = self.close_layers_changing_mount(root, new_parent);
        let focused: SmallVec<[_; 1]> = self
            .focused_seats()
            .filter(|&(_, id)| self.is_within(id, root))
            .map(|(seat, id)| {
                let surface = self
                    .focus_surface(seat)
                    .unwrap_or_else(|| self.interaction_root(root));
                (seat, id, surface, self.focus_trap(surface, seat))
            })
            .collect();
        if retires_sessions {
            self.cancel_text_edits_in(root);
            self.retire_node_input(root);
        } else {
            if old_parent.is_some() {
                self.cancel_presses_in(root);
                self.break_click_sequence_in(root);
                self.clear_hovers(Some(root));
            }
            self.stop_unheld_scroll_in(root);
        }
        self.apply_reparent(root, old_parent, new_parent);
        if !retires_sessions && old_parent.is_some() {
            self.cancel_unavailable_input();
        }
        for (seat, id, surface, trap) in focused {
            let loses_focus = retires_sessions
                || trap.is_some_and(|scope| !self.is_within(id, scope))
                || !self.can_interact_for_seat(surface, seat, id, Interaction::Focus);
            if loses_focus {
                if seat == SeatId::PRIMARY {
                    let _ = self.cancel_text_editing(id);
                }
                self.clear_focus_for_seat(seat);
                if let Some(scope) = trap {
                    self.focus_layer(surface, scope, seat, |_, _| true);
                }
            }
        }
        if mount_changed {
            self.reconcile_reparented_mount_layer_links(root);
        }
        if previous != next {
            self.retire_detached_layers(Some(root));
        }
    }

    fn blur_layer_edits(&mut self, root: NodeId) {
        if self.text_edits.is_empty() {
            return;
        }
        let mut pending: SmallVec<[NodeId; 16]> = smallvec![root];
        while let Some(id) = pending.pop() {
            if self.is_text_editing(id) {
                self.blur_text(id, ChangeSource::Programmatic);
            }
            pending.extend(self.inline_children(id));
        }
    }

    fn blur_window(&mut self, root: NodeId, source: ChangeSource, transferring: bool) -> bool {
        self.clear_dismiss_key(root);
        self.clear_gamepad_axes(root);
        self.cancel_nav_continuations_in(root);
        let target = self
            .focused()
            .filter(|&id| self.can_interact_in(root, id, Interaction::Focus));
        let editor = target.filter(|&id| self.selection_edit(id).is_some());
        let editing = editor.filter(|&id| self.is_text_editing(id));
        if !transferring {
            if let Some(id) = editing {
                self.blur_editor_ime(root, id);
            } else if let Some(id) = editor {
                self.blur_text(id, source);
            }
        }
        self.cancel_key_chord(root);
        self.change_window_focus(root, false);
        let consumed = editing.is_some()
            | self.clear_pointers(root, false)
            | self.blur_surface_scroll(root)
            | self.leave_external_files(root).consumed
            | (!transferring && self.dismiss_blurred_layers(root, source));
        self.retire_tooltip_surface(root);
        consumed
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::{
        ChangeSource, FocusMode, NodeKind, NodeStyle, PointerButton, PointerId, PseudoState,
        SeatId, UiTree,
        behaviors::{Layer, LayerKind},
        input::{
            CandidateState, GestureDelivery, GestureRegistration, GestureSpec, InputDeviceId,
            OwnerStamp, PhysicalSequenceId, PointerSequenceKey,
        },
    };

    #[test]
    fn retiring_an_opener_closes_its_popup_chain_and_recovers_focus() {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, Default::default());
        let [outside, opener, popup, nested] = [(); 4].map(|_| {
            tree.spawn_child(surface, NodeKind::Box, Default::default())
                .unwrap()
        });
        let nested_opener = tree
            .spawn_child(popup, NodeKind::Box, Default::default())
            .unwrap();
        for node in [outside, nested_opener, nested] {
            tree.style_mut(node, |style| style.focus_mode = FocusMode::All)
                .unwrap();
        }
        tree.set_focus(Some(outside));
        for (panel, anchor) in [(popup, opener), (nested, nested_opener)] {
            tree.open_layer(
                surface,
                Layer::new(panel, LayerKind::Popover).with(|layer| layer.anchor = Some(anchor)),
            )
            .unwrap();
        }
        tree.set_focus(Some(nested));
        assert_eq!(tree.focused(), Some(nested));
        let hops = [popup, nested].map(|panel| tree.popup_hop_credential(surface, panel).unwrap());
        assert!(hops.iter().all(|&hop| tree.validate_popup_hop(hop)));

        tree.retire_occupant(opener).unwrap();

        assert_eq!(tree.layer_open_generation(popup), None);
        assert_eq!(tree.layer_open_generation(nested), None);
        assert!(hops.iter().all(|&hop| !tree.validate_popup_hop(hop)));
        assert_eq!(tree.focused(), Some(outside));
    }

    #[test]
    fn retiring_a_focused_editor_invalidates_ime_and_keeps_the_focus_slot() {
        let mut tree = UiTree::new();
        let editor = tree.spawn(
            NodeKind::Text("original".into()),
            NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
        );
        tree.set_text_input(editor, Some(Default::default()));
        tree.set_focus(Some(editor));
        assert!(tree.is_text_editing(editor));
        let edit = tree.text_edit(editor).unwrap();
        let revision = edit.doc_revision();
        let incarnation = edit.editor_incarnation();
        let ime_epoch = tree.text_ime_epoch(editor);

        tree.retire_occupant(editor).unwrap();

        assert_eq!(tree.focused(), Some(editor));
        let edit = tree.current_text_edit(editor).unwrap();
        assert!(edit.doc_revision() > revision);
        assert_ne!(edit.editor_incarnation(), incarnation);
        assert_ne!(tree.text_ime_epoch(editor), ime_epoch);
        assert!(!tree.is_text_editing(editor));
        assert!(!tree.commit_text(editor, editor, "stale", ChangeSource::Keyboard));
        assert_eq!(tree.text_edit(editor).unwrap().draft(), "original");
        tree.set_text_editing(editor, true);
        tree.resume_text_ime(editor, editor);
        assert!(tree.commit_text(editor, editor, "new", ChangeSource::Keyboard));
    }

    #[test]
    fn mount_local_modal_revokes_blocked_gestures_without_cancelling_a_sibling_mount() {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let [left, right] = [(); 2].map(|_| {
            tree.spawn_child(surface, NodeKind::Box, Default::default())
                .unwrap()
        });
        let lifetime = Arc::new(());
        for mount in [left, right] {
            tree.set_mount_interaction_limits(mount, Arc::downgrade(&lifetime), 4, 4)
                .unwrap();
        }
        let modal = tree
            .spawn_child(left, NodeKind::Box, Default::default())
            .unwrap();
        let [
            (left_key, left_id, left_candidate),
            (right_key, right_id, right_candidate),
        ] = [(left, 1), (right, 2)].map(|(node, serial)| {
            let key = PointerSequenceKey {
                device: InputDeviceId(serial),
                pointer: PointerId::Mouse,
                button: PointerButton::Primary,
                sequence: PhysicalSequenceId(serial),
            };
            let id = tree
                .begin_pointer_sequence(surface, SeatId::PRIMARY, key, [0.0; 2], 0)
                .unwrap();
            let candidate = tree
                .register_gesture_candidate(
                    id,
                    GestureRegistration {
                        owner: OwnerStamp {
                            node,
                            occupant: tree.occupant_epoch(node).unwrap(),
                            registration_gen: 0,
                        },
                        spec: GestureSpec::FreeDrag { slop: 5.0 },
                        depth: 1,
                        immediate: false,
                        strict_tap: false,
                    },
                )
                .unwrap();
            assert!(tree.seal_pointer_sequence(id).is_empty());
            (key, id, candidate)
        });

        tree.open_layer(surface, Layer::new(modal, LayerKind::Modal))
            .unwrap();
        assert_eq!(
            tree.gesture_arena()
                .candidate_state(left_id, left_candidate),
            Some(CandidateState::Rejected)
        );
        assert_ne!(
            tree.gesture_arena()
                .candidate_state(right_id, right_candidate),
            Some(CandidateState::Rejected)
        );
        assert!(
            tree.advance_pointer_sequence(left_key, [20.0, 0.0], 1)
                .is_empty()
        );
        let events = tree.advance_pointer_sequence(right_key, [20.0, 0.0], 1);
        assert!(events.iter().any(|event| event.candidate == right_candidate
            && event.delivery == GestureDelivery::Begin { delta: [20.0, 0.0] }));

        let occupant = tree.occupant_id(right).unwrap();
        tree.retire_occupant(right).unwrap();
        assert_eq!(tree.cancel_gestures_for_occupant(occupant), 0);
        assert!(
            tree.end_pointer_sequence(right_key, [20.0, 0.0], 2, true)
                .is_empty()
        );
    }

    #[test]
    fn clear_focus_retires_the_target_and_ancestry_when_the_seat_has_no_surface() {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
        let target = tree
            .spawn_child(
                surface,
                NodeKind::Box,
                NodeStyle::default().with(|style| style.focus_mode = crate::FocusMode::All),
            )
            .unwrap();
        let seat = SeatId(1);
        assert!(tree.set_focus_for_seat(surface, seat, target));
        tree.remove_focus_node(surface);
        assert_eq!(tree.focus_surface(seat), None);
        assert!(tree.pseudo_state(target).contains(PseudoState::FOCUSED));
        assert!(
            tree.pseudo_state(surface)
                .contains(PseudoState::FOCUS_WITHIN)
        );

        tree.clear_focus_for_seat(seat);
        assert_eq!(tree.focused_for_seat(seat), None);
        assert_eq!(tree.focus_surface(seat), None);
        assert!(!tree.pseudo_state(target).contains(PseudoState::FOCUSED));
        assert!(
            !tree
                .pseudo_state(surface)
                .contains(PseudoState::FOCUS_WITHIN)
        );
    }
}
