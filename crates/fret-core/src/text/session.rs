use std::sync::Arc;

use super::{DocRevision, TextEditState, buffer::EditBuffer};
use crate::{ChangeSource, NodeId, OccupantId, SeatId, SeatStamp, UiTree, behaviors::Interaction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EditorOwner {
    pub surface: OccupantId,
    pub seat: SeatStamp,
}

#[derive(Debug)]
pub(super) struct EditorSession {
    pub owner: EditorOwner,
    pub baseline: Arc<EditBuffer>,
}

/// Credentials for a deferred input operation against the current document and seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextInputStamp {
    pub occupant: OccupantId,
    pub surface: OccupantId,
    pub seat: SeatStamp,
    focus_revision: u64,
    doc_revision: DocRevision,
}

impl TextEditState {
    pub(super) fn owner(&self) -> Option<EditorOwner> {
        self.session.as_ref().map(|session| session.owner)
    }
}

impl UiTree {
    pub(crate) fn caret_elapsed(&self, id: NodeId) -> f32 {
        self.selection_edit(id)
            .map_or(0.0, |edit| edit.caret_elapsed)
    }

    pub(crate) fn set_caret_elapsed(&mut self, id: NodeId, elapsed: f32) {
        if let Some(edit) = self.text_edit_mut(id) {
            edit.caret_elapsed = elapsed;
        }
    }

    pub(crate) fn owns_text_session(&self, root: NodeId, seat: SeatId, id: NodeId) -> bool {
        self.current_text_edit(id)
            .and_then(TextEditState::owner)
            .is_some_and(|owner| {
                owner.seat == self.seat_stamp(seat)
                    && owner.surface.node == root
                    && owner.surface.is_live_in(self)
            })
    }

    pub(crate) fn text_selection_seat(&self, root: NodeId, id: NodeId) -> Option<SeatId> {
        let edit = self.selection_edit(id)?;
        if let Some(owner) = edit.owner() {
            let seat = owner.seat.seat;
            return (self.owns_text_session(root, seat, id)
                && self.focused_for_seat(seat) == Some(id))
            .then_some(seat);
        }
        // Read-only editors and selectable prose share one retained selection.
        self.focused_seats().find_map(|(seat, target)| {
            (target == id && self.focus_surface(seat) == Some(root)).then_some(seat)
        })
    }

    pub(super) fn text_selection_surface(&self, id: NodeId) -> Option<NodeId> {
        let edit = self.selection_edit(id)?;
        if let Some(owner) = edit.owner() {
            return (self.focused_for_seat(owner.seat.seat) == Some(id))
                .then_some(owner.surface.node);
        }
        self.focused_seats()
            .find_map(|(seat, target)| (target == id).then(|| self.focus_surface(seat)).flatten())
    }

    pub(crate) fn focused_text_editor(&self, root: NodeId, seat: SeatId) -> Option<NodeId> {
        self.focused_for_seat(seat).filter(|&id| {
            self.owns_text_session(root, seat, id)
                && self.can_interact_for_seat(root, seat, id, Interaction::Focus)
        })
    }

    pub(crate) fn text_input_stamp(
        &self,
        root: NodeId,
        seat: SeatId,
        id: NodeId,
    ) -> Option<TextInputStamp> {
        Some(TextInputStamp {
            occupant: self.occupant_id(id)?,
            surface: self.occupant_id(root)?,
            seat: self.seat_stamp(seat),
            focus_revision: self.focus_revision_for_seat(seat),
            doc_revision: self.current_text_edit(id)?.doc_revision(),
        })
    }

    pub(crate) fn move_text_session_surface(&mut self, id: NodeId, seat: SeatId, root: NodeId) {
        let Some(surface) = self.occupant_id(root) else {
            return;
        };
        let stamp = self.seat_stamp(seat);
        if let Some(session) = self
            .text_edit_mut(id)
            .and_then(|edit| edit.session.as_mut())
            && session.owner.seat == stamp
        {
            session.owner.surface = surface;
        }
    }

    pub(crate) fn cancel_text_sessions_for_seat(&mut self, seat: SeatId) {
        let editors: smallvec::SmallVec<[_; 1]> = self
            .text_edits
            .iter()
            .filter_map(|(id, edit)| (edit.owner()?.seat.seat == seat).then_some(id))
            .collect();
        for id in editors {
            let _ = self.cancel_text_editing(id);
        }
    }

    pub(crate) fn cancel_text_session_owned_by(&mut self, id: NodeId, seat: SeatId) {
        if self
            .current_text_edit(id)
            .and_then(TextEditState::owner)
            .is_some_and(|owner| owner.seat == self.seat_stamp(seat))
        {
            let _ = self.cancel_text_editing(id);
        }
    }

    pub(crate) fn blur_text_sessions_for_window(
        &mut self,
        root: NodeId,
        source: ChangeSource,
        transferring: bool,
    ) -> bool {
        let mut editing = false;
        let mut after = None;
        while let Some((seat, id)) = self.next_focused_seat(after) {
            after = Some(seat);
            if !self.can_interact_for_seat(root, seat, id, Interaction::Focus) {
                continue;
            }
            let surface = self.focus_surface(seat).unwrap_or(root);
            if self.owns_text_session(surface, seat, id) {
                editing = true;
                if !transferring {
                    self.with_input_origin(surface, seat, |tree| tree.blur_editor_ime(surface, id));
                }
            } else if !transferring && self.visible_text_seat(surface, id) == Some(seat) {
                self.blur_text_for_seat(id, seat, source);
            }
        }
        editing
    }

    pub(crate) fn focus_text_sessions_for_window(&mut self, root: NodeId) -> bool {
        let mut editing = false;
        let mut after = None;
        while let Some((seat, id)) = self.next_focused_seat(after) {
            after = Some(seat);
            if self.can_interact_for_seat(root, seat, id, Interaction::Focus) {
                self.sync_focus_surface(root, seat);
                editing |= self.focus_text_for_seat(root, seat, id);
            }
        }
        editing
    }

    pub(crate) fn resume_text_sessions_in(&mut self, root: NodeId) {
        let mut after = None;
        while let Some((seat, id)) = self.next_focused_seat(after) {
            after = Some(seat);
            if self.is_text_input(id)
                && !self.is_text_editing(id)
                && self.surface_ancestors(id).any(|ancestor| ancestor == root)
            {
                let surface = self
                    .focus_surface(seat)
                    .unwrap_or_else(|| self.interaction_root(id));
                let _ = self.begin_text_for_seat(surface, seat, id);
            }
        }
    }
}
