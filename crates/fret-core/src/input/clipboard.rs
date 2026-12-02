use crate::{NodeId, UiTree, behaviors::Interaction};

use super::{ChangeSource, InputResponse, KeyStroke, SurfaceOrigin};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardIntent {
    Copy,
    Cut,
    Paste,
}

/// A keyboard request for the presenter to service with its clipboard implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardRequest {
    intent: ClipboardIntent,
    target: NodeId,
    surface: SurfaceOrigin,
    identity: u64,
    selection: [usize; 2],
}

impl ClipboardRequest {
    pub fn intent(self) -> ClipboardIntent {
        self.intent
    }

    pub fn target(self) -> NodeId {
        self.target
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
        let selection = editor.selection();
        let request = (!repeat
            && !editor.composing()
            && (intent == ClipboardIntent::Paste || self.copy_selection(root).is_some()))
        .then(|| ClipboardRequest {
            intent,
            target: id,
            surface: self.surface_origin(root),
            identity: self.semantics_id(id),
            selection: [selection.start, selection.end],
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
            target,
            surface,
            identity,
            selection,
            ..
        } = request;
        surface == self.surface_origin(surface.root)
            && self.focused() == Some(target)
            && self.window_has_focus(surface.root)
            && self.can_interact_in(surface.root, target, interaction)
            && self.semantics_id(target) == identity
            && self.selection_edit(target).is_some_and(|edit| {
                !edit.composing() && edit.selection() == (selection[0]..selection[1])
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
            .then(|| self.copy_selection(request.surface.root))
            .flatten()
    }

    /// Deletes the selection after the presenter successfully writes it to the clipboard.
    #[must_use]
    pub fn confirm_clipboard_cut(&mut self, request: ClipboardRequest) -> bool {
        request.intent == ClipboardIntent::Cut
            && self.clipboard_request_is_current(request, Interaction::Edit)
            && self
                .cut_selection(request.surface.root, ChangeSource::Keyboard)
                .is_some()
    }

    /// Pastes clipboard text into the same focused editor and selection that requested it.
    #[must_use]
    pub fn apply_clipboard_paste(&mut self, request: ClipboardRequest, text: &str) -> bool {
        request.intent == ClipboardIntent::Paste
            && self.clipboard_request_is_current(request, Interaction::Edit)
            && self.paste_text(request.surface.root, text, ChangeSource::Keyboard)
    }
}
