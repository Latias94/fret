use crate::{NodeId, OccupantId, SeatId, UiTree, behaviors::Interaction, text::DocRevision};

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
    occupant: OccupantId,
    surface_root: NodeId,
    focus_revision: u64,
    doc_revision: DocRevision,
}

impl ClipboardRequest {
    /// Returns the clipboard operation for the host to service.
    pub fn intent(self) -> ClipboardIntent {
        self.intent
    }

    /// Returns the node that issued the request. Settlement validates its captured revision.
    pub fn target(self) -> NodeId {
        self.occupant.node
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
        let editor = self.selection_edit(id)?;
        if !self.can_interact_in(root, id, interaction)
            || interaction == Interaction::Edit && !self.is_text_editing(id)
        {
            return None;
        }
        let occupant = self.occupant_id(id)?;
        let request = (!repeat
            && !editor.composing()
            && (intent == ClipboardIntent::Paste || self.copy_selection(root).is_some()))
        .then(|| ClipboardRequest {
            intent,
            occupant,
            surface_root: root,
            focus_revision: self.focus_revision_for_seat(SeatId::PRIMARY),
            doc_revision: editor.doc_revision(),
        });
        self.cancel_key_chord(root);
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
        let ClipboardRequest {
            occupant,
            surface_root,
            focus_revision,
            doc_revision,
            ..
        } = request;
        let target = occupant.node;
        occupant.is_live_in(self)
            && self.focused() == Some(target)
            && self.focus_revision_for_seat(SeatId::PRIMARY) == focus_revision
            && self.window_has_focus(surface_root)
            && self.can_interact_in(surface_root, target, interaction)
            && self.selection_edit(target).is_some_and(|edit| {
                edit.doc_revision() == doc_revision
                    && !edit.composing()
                    && (interaction == Interaction::Read || edit.is_editing())
            })
    }

    /// Borrows the text to write for a current copy or cut request.
    pub fn clipboard_text(&self, request: ClipboardRequest) -> Option<&str> {
        let interaction = match request.intent {
            ClipboardIntent::Copy => Interaction::Read,
            ClipboardIntent::Cut => Interaction::Edit,
            ClipboardIntent::Paste => return None,
        };
        self.clipboard_request_is_current(request, interaction)
            .then(|| self.copy_selection(request.surface_root))
            .flatten()
    }

    /// Deletes the selection after the presenter successfully writes it to the clipboard.
    #[must_use]
    pub fn confirm_clipboard_cut(&mut self, request: ClipboardRequest) -> bool {
        request.intent == ClipboardIntent::Cut
            && self.clipboard_request_is_current(request, Interaction::Edit)
            && self
                .cut_selection(request.surface_root, ChangeSource::Keyboard)
                .is_some()
    }

    /// Pastes clipboard text into the same focused editor and selection that requested it.
    #[must_use]
    pub fn apply_clipboard_paste(&mut self, request: ClipboardRequest, text: &str) -> bool {
        request.intent == ClipboardIntent::Paste
            && self.clipboard_request_is_current(request, Interaction::Edit)
            && self.paste_text(request.surface_root, text, ChangeSource::Keyboard)
    }
}
