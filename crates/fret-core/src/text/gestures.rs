use parley::{Affinity, Selection};

use super::{TextEditState, geometry::Caret};
use crate::{DirtyFlags, NodeId, UiTree, behaviors::Interaction};

#[derive(Debug, Clone, Copy)]
enum SelectionUnit {
    Caret,
    Word,
    Line,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct SelectionGesture {
    span: [Caret; 2],
    unit: SelectionUnit,
}

impl TextEditState {
    pub(crate) fn selectable(&self) -> bool {
        self.selectable
    }
}

impl UiTree {
    /// Enables pointer selection and copying on plain text or rich prose.
    pub fn set_text_selectable(&mut self, id: NodeId, selectable: bool) {
        if self.is_text_selectable(id) == selectable {
            return;
        }
        if selectable && !self.is_text_input(id) {
            let _ = self.cancel_text_editing(id);
        }
        let Some(edit) = self.text_state_mut(id) else {
            return;
        };
        edit.selectable = selectable;
        edit.selection_gesture = None;
        if !selectable && edit.config().is_none() && !edit.is_editing() {
            self.text_edits.remove(id);
        }
        self.refresh_text_pseudo(id);
        self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::A11Y);
    }

    pub fn is_text_selectable(&self, id: NodeId) -> bool {
        self.text_edit(id).is_some_and(TextEditState::selectable)
    }

    pub(crate) fn text_selection_visible(&self, root: NodeId, id: NodeId) -> bool {
        self.focused() == Some(id)
            && self.selection_edit(id).is_some()
            && self.can_interact_in(root, id, Interaction::Read)
    }

    pub(crate) fn start_text_selection(
        &mut self,
        root: NodeId,
        id: NodeId,
        point: [f32; 2],
        count: u8,
        extend: bool,
    ) {
        let Some(edit) = self.pointer_selection_edit(root, id) else {
            return;
        };
        let unit = if extend {
            SelectionUnit::Caret
        } else {
            match count {
                2 => SelectionUnit::Word,
                3 => SelectionUnit::Line,
                _ => SelectionUnit::Caret,
            }
        };
        let previous = edit.visual_selection();
        let mut span = self
            .selection_span_at(id, edit, point, unit)
            .unwrap_or([previous[1]; 2]);
        if extend && (edit.is_editing() || edit.selection_gesture.is_some()) {
            span[0] = previous[0];
        }
        self.text_edits[id].selection_gesture = Some(SelectionGesture { span, unit });
        self.set_visual_selection(id, span, None);
    }

    pub(crate) fn extend_text_selection(&mut self, root: NodeId, id: NodeId, point: [f32; 2]) {
        let Some(edit) = self.pointer_selection_edit(root, id) else {
            return;
        };
        let Some(SelectionGesture { span, unit }) = edit.selection_gesture else {
            return;
        };
        let Some(next) = self.selection_span_at(id, edit, point, unit) else {
            return;
        };
        let selection = match unit {
            SelectionUnit::Caret => [span[0], next[1]],
            _ if next[0].byte < span[0].byte => [span[1], next[0]],
            _ => [span[0], next[1]],
        };
        self.set_visual_selection(id, selection, None);
    }

    fn pointer_selection_edit(&self, root: NodeId, id: NodeId) -> Option<&TextEditState> {
        if self.focused() != Some(id) || !self.can_interact_in(root, id, Interaction::Read) {
            return None;
        }
        self.selection_edit(id).filter(|edit| !edit.composing())
    }

    fn selection_span_at(
        &self,
        id: NodeId,
        edit: &TextEditState,
        point: [f32; 2],
        unit: SelectionUnit,
    ) -> Option<[Caret; 2]> {
        let make_caret = || Some([self.text_caret_at(id, edit, point)?; 2]);
        if matches!(unit, SelectionUnit::Caret) {
            return make_caret();
        }
        let [x, y] = self.node_inverse(id)?.point(point);
        edit.geometry(|g, [sx, sy]| {
            let scale = g.layout.scale();
            let [x, y] = [
                (x - g.content.x + sx) * scale,
                (y - g.content.y + sy) * scale,
            ];
            let selection = match unit {
                SelectionUnit::Word => Selection::word_from_point(&g.layout, x, y),
                SelectionUnit::Line => Selection::hard_line_from_point(&g.layout, x, y),
                SelectionUnit::Caret => unreachable!(),
            };
            let [a, b] = [g.logical(selection.anchor()), g.logical(selection.focus())];
            let [mut a, mut b] = if a.byte > b.byte { [b, a] } else { [a, b] };
            if matches!(unit, SelectionUnit::Word)
                && g.mask.is_none()
                && let Some(word) = edit.draft.get(a.byte..b.byte)
                && !word.trim().is_empty()
            {
                let start = a.byte + word.len() - word.trim_start().len();
                let end = a.byte + word.trim_end().len();
                if start != a.byte {
                    a = Caret {
                        byte: start,
                        affinity: Affinity::Downstream,
                    };
                }
                if end != b.byte {
                    b = Caret {
                        byte: end,
                        affinity: Affinity::Upstream,
                    };
                }
            }
            [a, b]
        })
        .or_else(make_caret)
    }
}
