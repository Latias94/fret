use crate::{NodeId, UiTree, behaviors::Interaction, text::TextInputStamp};

use super::{ChangeSource, InputResponse, KeyStroke};

/// Clipboard operation requested by a focused editor's keyboard shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardIntent {
    /// Writes the selected text to the host clipboard.
    Copy,
    /// Writes the selected text to the host clipboard and removes the selection.
    Cut,
    /// Reads the host clipboard and inserts its text into the editor.
    Paste,
}

/// A keyboard request bound to a focused editor's current document revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardRequest {
    intent: ClipboardIntent,
    input: TextInputStamp,
}

impl ClipboardRequest {
    /// Returns the clipboard operation for the host to service.
    pub fn intent(self) -> ClipboardIntent {
        self.intent
    }

    /// Returns the node that issued the request. Settlement validates its captured revision.
    pub fn target(self) -> NodeId {
        self.input.occupant.node
    }
}

impl UiTree {
    pub(super) fn clipboard_key(
        &mut self,
        root: NodeId,
        id: NodeId,
        stroke: &KeyStroke,
        repeat: bool,
    ) -> Option<InputResponse> {
        let platform = self.shortcut_platform();
        let intent = if stroke.primary_letter_for(platform, b'c') {
            ClipboardIntent::Copy
        } else if stroke.primary_letter_for(platform, b'x') {
            ClipboardIntent::Cut
        } else if stroke.primary_letter_for(platform, b'v') {
            ClipboardIntent::Paste
        } else {
            return None;
        };
        let interaction = if intent == ClipboardIntent::Copy {
            Interaction::Read
        } else {
            Interaction::Edit
        };
        let seat = self.event_seat();
        let editor = self.selection_edit(id)?;
        if self.visible_text_seat(root, id) != Some(seat)
            || interaction == Interaction::Edit
                && (!self.owns_text_session(root, seat, id)
                    || !self.can_interact_for_seat(root, seat, id, interaction))
        {
            return None;
        }
        let input = self.text_input_stamp(root, seat, id)?;
        let request = (!repeat
            && !editor.composing()
            && (intent == ClipboardIntent::Paste
                || self.copy_selection_for_seat(root, seat).is_some()))
        .then_some(ClipboardRequest { intent, input });
        self.cancel_key_chords_on_seat(root, seat);
        Some(InputResponse {
            clipboard: request,
            ..InputResponse::routed(Some(id), true)
        })
    }

    fn clipboard_request_is_current(
        &self,
        request: ClipboardRequest,
        interaction: Interaction,
    ) -> bool {
        let target = request.target();
        let root = request.input.surface.node;
        let seat = request.input.seat.seat;
        self.text_input_stamp(root, seat, target) == Some(request.input)
            && self.window_has_focus(root)
            && self.visible_text_seat(root, target) == Some(seat)
            && self
                .selection_edit(target)
                .is_some_and(|edit| !edit.composing())
            && (interaction == Interaction::Read
                || self.owns_text_session(root, seat, target)
                    && self.can_interact_for_seat(root, seat, target, interaction))
    }

    /// Borrows the text to write for a current copy or cut request.
    pub fn clipboard_text(&self, request: ClipboardRequest) -> Option<&str> {
        let interaction = match request.intent {
            ClipboardIntent::Copy => Interaction::Read,
            ClipboardIntent::Cut => Interaction::Edit,
            ClipboardIntent::Paste => return None,
        };
        self.clipboard_request_is_current(request, interaction)
            .then(|| {
                self.copy_selection_for_seat(request.input.surface.node, request.input.seat.seat)
            })
            .flatten()
    }

    /// Deletes the selection after the presenter successfully writes it to the clipboard.
    #[must_use]
    pub fn confirm_clipboard_cut(&mut self, request: ClipboardRequest) -> bool {
        let root = request.input.surface.node;
        request.intent == ClipboardIntent::Cut
            && self.clipboard_request_is_current(request, Interaction::Edit)
            && self.with_input_origin(root, request.input.seat.seat, |tree| {
                tree.cut_focused_selection(root, ChangeSource::Keyboard)
                    .is_some()
            })
    }

    /// Pastes clipboard text into the same focused editor and selection that requested it.
    #[must_use]
    pub fn apply_clipboard_paste(&mut self, request: ClipboardRequest, text: &str) -> bool {
        let root = request.input.surface.node;
        request.intent == ClipboardIntent::Paste
            && self.clipboard_request_is_current(request, Interaction::Edit)
            && self.with_input_origin(root, request.input.seat.seat, |tree| {
                tree.paste_focused_text(root, text, ChangeSource::Keyboard)
            })
    }
}
