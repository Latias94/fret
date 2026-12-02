use parley::{Affinity, Selection};

use super::{TextEditState, geometry::Caret};
use crate::{DirtyFlags, NodeId, PointerId, SeatId, UiTree, value::update};

const SELECTION_FRAME: f32 = 1.0 / 60.0;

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
    pointer: PointerId,
    pending_press: Option<[f32; 2]>,
    outside_point: Option<[f32; 2]>,
}

#[derive(Clone, Copy)]
struct SelectionEdge {
    point: [f32; 2],
    overrun: [f32; 2],
}

impl SelectionEdge {
    fn scroll(self, dt: f32) -> [f32; 2] {
        self.overrun.map(|distance| {
            if distance == 0.0 {
                0.0
            } else {
                distance.signum() * (80.0 + distance.abs().min(100.0) * 8.0) * dt.min(0.1)
            }
        })
    }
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
        self.mark_dirty(
            id,
            DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::A11Y,
        );
    }

    pub fn is_text_selectable(&self, id: NodeId) -> bool {
        self.text_edit(id).is_some_and(TextEditState::selectable)
    }

    pub(crate) fn start_text_selection(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        id: NodeId,
        point: [f32; 2],
        (count, extend, focused_now): (u8, bool, bool),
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
        let preserve = focused_now
            && count == 1
            && !extend
            && edit
                .config()
                .is_some_and(|config| config.select_all_on_focus);
        self.text_edits[id].selection_gesture = Some(SelectionGesture {
            span,
            unit,
            pointer,
            pending_press: preserve.then_some(point),
            outside_point: None,
        });
        if !preserve {
            self.set_visual_selection(id, span, None);
        }
    }

    pub(crate) fn extend_text_selection(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        id: NodeId,
        point: [f32; 2],
    ) {
        let Some(edit) = self.pointer_selection_edit(root, id) else {
            return;
        };
        let Some(mut gesture) = edit
            .selection_gesture
            .filter(|gesture| gesture.pointer == pointer)
        else {
            return;
        };
        if let Some(start) = gesture.pending_press.take() {
            let dx = point[0] - start[0];
            let dy = point[1] - start[1];
            if dx * dx + dy * dy < self.gesture_slop(pointer).powi(2) {
                return;
            }
        }
        let edge = edit.config().and_then(|_| self.selection_edge(id, point));
        gesture.outside_point = edge.map(|_| point);
        self.text_edits[id].selection_gesture = Some(gesture);
        if let Some(edge) = edge {
            self.scroll_text_selection(id, gesture, edge, SELECTION_FRAME);
        } else {
            self.select_text_at_point(id, gesture, point);
        }
    }

    pub(crate) fn text_selection_scroll_active(&self, root: NodeId) -> bool {
        self.selection_scroll(root).is_some_and(|(id, _, edge)| {
            self.text_edits[id]
                .geometry(|geometry, scroll| {
                    geometry.scroll_by(scroll, edge.scroll(SELECTION_FRAME)) != scroll
                })
                .unwrap_or(false)
        })
    }

    pub(crate) fn selection_drag_target(
        &self,
        pointer: PointerId,
        captured: NodeId,
    ) -> Option<NodeId> {
        let target = self.focused()?;
        let root = self.focus_surface(SeatId::PRIMARY)?;
        let gesture = self
            .pointer_selection_edit(root, target)?
            .selection_gesture?;
        (gesture.pointer == pointer
            && gesture.pending_press.is_none()
            && self.is_within(captured, target))
        .then_some(target)
    }

    pub(crate) fn refresh_text_selection_point(
        &mut self,
        id: NodeId,
        pointer: PointerId,
        point: [f32; 2],
    ) {
        if let Some(gesture) = self
            .selection_edit(id)
            .and_then(|edit| edit.selection_gesture)
            .filter(|gesture| gesture.pointer == pointer)
        {
            let point = self
                .selection_edge(id, point)
                .map_or(point, |edge| edge.point);
            self.select_text_at_point(id, gesture, point);
        }
    }

    pub(crate) fn tick_text_selection_scroll(&mut self, dt: f32) -> bool {
        if dt <= 0.0 {
            return false;
        }
        let Some((id, gesture, edge)) = self
            .focus_surface(SeatId::PRIMARY)
            .and_then(|root| self.selection_scroll(root))
        else {
            return false;
        };
        self.scroll_text_selection(id, gesture, edge, dt)
    }

    fn selection_scroll(&self, root: NodeId) -> Option<(NodeId, SelectionGesture, SelectionEdge)> {
        let id = self.focused()?;
        let gesture = self.text_edit(id)?.selection_gesture?;
        let point = gesture.outside_point?;
        let capture = self.pointer_capture(gesture.pointer)?;
        if self.pointer_press_count(gesture.pointer).is_none()
            || !self.is_within(capture.target, id)
            || self.focus_surface(SeatId::PRIMARY) != Some(root)
            || !self.window_has_focus(root)
        {
            return None;
        }
        self.pointer_selection_edit(root, id)?;
        Some((id, gesture, self.selection_edge(id, point)?))
    }

    fn selection_edge(&self, id: NodeId, point: [f32; 2]) -> Option<SelectionEdge> {
        let content = self.content_bounds(id)?;
        let [x, y] = self.layout_point(id, point)?;
        if ![x, y].into_iter().all(f32::is_finite) {
            return None;
        }
        let edge = [
            x.clamp(content.x, content.x + content.width.max(0.0)),
            y.clamp(content.y, content.y + content.height.max(0.0)),
        ];
        let overrun = [x - edge[0], y - edge[1]];
        if overrun == [0.0; 2] {
            return None;
        }
        Some(SelectionEdge {
            point: self.node_to_surface(id)?.point(edge)?,
            overrun,
        })
    }

    fn scroll_text_selection(
        &mut self,
        id: NodeId,
        gesture: SelectionGesture,
        edge: SelectionEdge,
        dt: f32,
    ) -> bool {
        let edit = &mut self.text_edits[id];
        let before = edit.selection_state();
        let scrolled = edit
            .geometry(|geometry, scroll| geometry.scroll_by(scroll, edge.scroll(dt)))
            .is_some_and(|scroll| update(&mut edit.viewport.edit_scroll, scroll));
        self.select_text_at_point(id, gesture, edge.point);
        if scrolled {
            self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::A11Y);
        }
        scrolled || self.text_edits[id].selection_state() != before
    }

    fn select_text_at_point(&mut self, id: NodeId, gesture: SelectionGesture, point: [f32; 2]) {
        let SelectionGesture { span, unit, .. } = gesture;
        let edit = &self.text_edits[id];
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
        if !self.is_text_selection_visible(root, id) {
            return None;
        }
        self.selection_edit(id).filter(|edit| !edit.composing())
    }

    pub(crate) fn prepare_primary_paste(
        &mut self,
        root: NodeId,
        id: NodeId,
        point: [f32; 2],
    ) -> bool {
        use crate::behaviors::{FocusCause, Interaction};

        if !self.window_has_focus(root)
            || !self.can_interact_in(root, id, Interaction::Edit)
            || !self.text_edit(id).is_some_and(|edit| {
                !edit.composing()
                    && edit
                        .config()
                        .is_some_and(|config| config.middle_mouse_paste)
            })
            || !self.focus_in(root, SeatId::PRIMARY, Some(id), FocusCause::Pointer)
            || self.focused() != Some(id)
            || !self.is_text_editing(id)
        {
            return false;
        }
        if let Some(caret) = self
            .text_edit(id)
            .and_then(|edit| self.text_caret_at(id, edit, point))
        {
            self.set_visual_selection(id, [caret; 2], None);
        }
        true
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
        edit.geometry(|g, scroll| {
            let [x, y] = self.installed_text_point(id, point, g, scroll)?;
            let selection = match unit {
                SelectionUnit::Word => Selection::word_from_point(&g.layout, x, y),
                SelectionUnit::Line => Selection::hard_line_from_point(&g.layout, x, y),
                SelectionUnit::Caret => unreachable!(),
            };
            let [a, b] = [g.logical(selection.anchor()), g.logical(selection.focus())];
            let [mut a, mut b] = if a.byte > b.byte { [b, a] } else { [a, b] };
            if matches!(unit, SelectionUnit::Word)
                && !g.masked()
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
            Some([a, b])
        })
        .flatten()
        .or_else(make_caret)
    }
}
