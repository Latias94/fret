use fret_core::{NodeId, UiTree};

use crate::controls::pointer_lease::PointerLease;

impl PointerLease {
    pub(in crate::runtime) fn claim_popup_press(&mut self, tree: &mut UiTree) -> bool {
        if self.is_live(tree) {
            self.claim(tree, None)
        } else {
            // Read-only targets can still open a popup.
            self.is_pointer_live(tree) && self.claim_pointer(tree, true)
        }
    }

    pub(in crate::runtime) fn transfer_popup_press(
        &mut self,
        tree: &mut UiTree,
        target: NodeId,
        capture_was_held: bool,
    ) -> bool {
        let Some(owner) = tree.occupant_id(target) else {
            return false;
        };
        let mut next = *self;
        next.owner = owner;
        if !next.is_pointer_live(tree) {
            return false;
        }
        if self.has_capture(tree) {
            if tree.transfer_pointer_capture_for_device(self.device(), self.pointer(), target) {
                next.capture_token =
                    tree.controller_capture_token_for_device(self.device(), self.pointer());
            } else if self.capture_token.is_some() && !next.is_live(tree) {
                self.release(tree);
                if !next.claim_pointer(tree, true) {
                    return false;
                }
            } else {
                return false;
            }
        } else if !capture_was_held
            || tree
                .pointer_capture_for_device(self.device(), self.pointer())
                .is_some()
            || !next.claim_popup_press(tree)
        {
            // Opening or closing a menu can retire the previous capture synchronously.
            return false;
        }
        *self = next;
        true
    }
}
