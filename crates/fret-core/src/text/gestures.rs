use parley::{Affinity, Selection};

use super::{
    RevisionRange, TextEditState,
    edit::{grapheme_ceil, grapheme_floor},
    geometry::Caret,
};
use crate::{DirtyFlags, InputDeviceId, NodeId, PointerId, SeatId, UiTree, value::update};

const SELECTION_FRAME: f32 = 1.0 / 60.0;

#[derive(Debug, Clone, Copy)]
enum SelectionUnit {
    Caret,
    Word,
    Line,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct SelectionGesture {
    anchor: RevisionRange,
    span: [Caret; 2],
    unit: SelectionUnit,
    pointer: (InputDeviceId, PointerId),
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

    fn selection_gesture(&self) -> Option<SelectionGesture> {
        let gesture = self.selection_gesture?;
        self.validate_range(gesture.anchor)?;
        Some(gesture)
    }
}

impl UiTree {
    /// Enables pointer selection and copying on plain text or rich prose.
    pub fn set_text_selectable(&mut self, id: NodeId, selectable: bool) {
        self.refresh_text_occupant(id);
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

    /// Reports whether the node is explicitly enabled for text selection outside editing.
    pub fn is_text_selectable(&self, id: NodeId) -> bool {
        self.text_edit(id).is_some_and(TextEditState::selectable)
    }

    pub(crate) fn start_text_selection(
        &mut self,
        root: NodeId,
        pointer: (InputDeviceId, PointerId),
        id: NodeId,
        point: [f32; 2],
        (count, extend, focused_now): (u8, bool, bool),
    ) {
        let seat = self.pointer_device_seat(pointer.0);
        let Some(edit) = self.pointer_selection_edit(root, seat, id) else {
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
        if extend
            && (edit.is_editing()
                || edit.selection_gesture().is_some()
                || (!focused_now && self.focused_for_seat(seat) == Some(id)))
        {
            span[0] = previous[0];
        }
        let preserve = focused_now
            && count == 1
            && !extend
            && edit
                .config()
                .is_some_and(|config| config.select_all_on_focus);
        if !preserve && !self.set_visual_selection(id, span, None) {
            return;
        }
        let edit = &mut self.text_edits[id];
        let [anchor, focus] = span.map(|caret| caret.byte);
        edit.selection_gesture = Some(SelectionGesture {
            anchor: edit.stamp_range(anchor.min(focus)..anchor.max(focus)),
            span,
            unit,
            pointer,
            pending_press: preserve.then_some(point),
            outside_point: None,
        });
    }

    pub(crate) fn extend_text_selection(
        &mut self,
        root: NodeId,
        pointer: (InputDeviceId, PointerId),
        id: NodeId,
        point: [f32; 2],
    ) {
        let seat = self.pointer_device_seat(pointer.0);
        let Some(edit) = self.pointer_selection_edit(root, seat, id) else {
            return;
        };
        let Some(mut gesture) = edit
            .selection_gesture()
            .filter(|gesture| gesture.pointer == pointer)
        else {
            return;
        };
        if let Some(start) = gesture.pending_press.take() {
            let dx = point[0] - start[0];
            let dy = point[1] - start[1];
            if dx * dx + dy * dy < self.gesture_slop(pointer.1).powi(2) {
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
        self.focused_seats().any(|(seat, _)| {
            self.selection_scroll(root, seat)
                .is_some_and(|(id, _, edge)| {
                    self.text_edits[id]
                        .geometry(|geometry, scroll| {
                            geometry.scroll_by(scroll, edge.scroll(SELECTION_FRAME)) != scroll
                        })
                        .unwrap_or(false)
                })
        })
    }

    pub(crate) fn selection_drag_target(
        &self,
        root: NodeId,
        pointer: (InputDeviceId, PointerId),
        captured: NodeId,
    ) -> Option<NodeId> {
        let seat = self.pointer_device_seat(pointer.0);
        let target = self.focused_for_seat(seat)?;
        let gesture = self
            .pointer_selection_edit(root, seat, target)?
            .selection_gesture()?;
        (gesture.pointer == pointer
            && gesture.pending_press.is_none()
            && self.is_within(captured, target))
        .then_some(target)
    }

    pub(crate) fn refresh_text_selection_point(
        &mut self,
        id: NodeId,
        pointer: (InputDeviceId, PointerId),
        point: [f32; 2],
    ) {
        if let Some(gesture) = self
            .selection_edit(id)
            .and_then(TextEditState::selection_gesture)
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
        let mut changed = false;
        let mut after = None;
        while let Some((seat, _)) = self.next_focused_seat(after) {
            after = Some(seat);
            if let Some((id, gesture, edge)) = self
                .focus_surface(seat)
                .and_then(|root| self.selection_scroll(root, seat))
            {
                changed |= self.scroll_text_selection(id, gesture, edge, dt);
            }
        }
        changed
    }

    fn selection_scroll(
        &self,
        root: NodeId,
        seat: SeatId,
    ) -> Option<(NodeId, SelectionGesture, SelectionEdge)> {
        let id = self.focused_for_seat(seat)?;
        let gesture = self
            .pointer_selection_edit(root, seat, id)?
            .selection_gesture()?;
        let point = gesture.outside_point?;
        let (device, pointer) = gesture.pointer;
        let capture = self.pointer_capture_for_device(device, pointer)?;
        if self.pointer_device_seat(device) != seat
            || self
                .pointer_press_count_for_device(device, pointer)
                .is_none()
            || !self.is_within(capture.target, id)
            || self.focus_surface(seat) != Some(root)
            || !self.window_has_focus(root)
        {
            return None;
        }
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
        let Some(edit) = self
            .text_edit_mut(id)
            .filter(|edit| edit.validate_range(gesture.anchor).is_some())
        else {
            return false;
        };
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

    fn select_text_at_point(&mut self, id: NodeId, mut gesture: SelectionGesture, point: [f32; 2]) {
        let SelectionGesture { span, unit, .. } = gesture;
        let Some(edit) = self.current_text_edit(id) else {
            return;
        };
        let Some(anchor) = edit.validate_range(gesture.anchor) else {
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
        if self.set_visual_selection(id, selection, None) {
            let edit = &mut self.text_edits[id];
            // The gesture owns this selection change and can carry its anchor forward.
            gesture.anchor = edit.stamp_range(anchor);
            edit.selection_gesture = Some(gesture);
        }
    }

    fn pointer_selection_edit(
        &self,
        root: NodeId,
        seat: SeatId,
        id: NodeId,
    ) -> Option<&TextEditState> {
        if self.visible_text_seat(root, id) != Some(seat) {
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
            || !self.current_text_edit(id).is_some_and(|edit| {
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
            let [x, y] = self.installed_text_point(id, point, edit, g, scroll)?;
            let selection = match unit {
                SelectionUnit::Word => Selection::word_from_point(&g.layout, x, y),
                SelectionUnit::Line => Selection::hard_line_from_point(&g.layout, x, y),
                SelectionUnit::Caret => unreachable!(),
            };
            let [a, b] = [g.logical(selection.anchor()), g.logical(selection.focus())];
            let [mut a, mut b] = if a.byte > b.byte { [b, a] } else { [a, b] };
            if matches!(unit, SelectionUnit::Word)
                && !g.masked()
                && let Some(word) = edit.draft().get(a.byte..b.byte)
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
            a.byte = grapheme_floor(edit.draft(), a.byte);
            b.byte = grapheme_ceil(edit.draft(), b.byte);
            Some([a, b])
        })
        .flatten()
        .or_else(make_caret)
    }
}

#[cfg(test)]
mod tests {
    use fret_render::Rect;

    use super::*;
    use crate::text::{TextLayoutCache, edit::tests::editor};

    #[test]
    fn external_shrink_rejects_a_drag_anchor_inside_a_utf8_scalar() {
        let (mut tree, id) = editor("A😀z");
        tree.node_mut(id)
            .unwrap()
            .set_bounds(Rect::new(0., 0., 180., 30.))
            .unwrap();
        let mut cache = TextLayoutCache::new();
        assert!(cache.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
        cache.refresh_editor(&mut tree, id, id).unwrap();
        let position = |tree: &UiTree, cache: &mut TextLayoutCache, utf16| {
            let caret = tree
                .bounds_for_range_utf16(id, crate::Utf16Range::new(utf16, utf16), cache)
                .unwrap();
            [caret.x, caret.y + caret.height * 0.5]
        };
        let pointer = PointerId::Mouse;
        let anchor = position(&tree, &mut cache, 1);
        let pointer = (InputDeviceId::DEFAULT, pointer);
        tree.start_text_selection(id, pointer, id, anchor, (1, false, false));
        for offset in [3, 4] {
            let target = position(&tree, &mut cache, offset);
            tree.extend_text_selection(id, pointer, id, target);
            assert_eq!(
                tree.selected_range_utf16(id),
                Some(crate::Utf16Range::new(1, offset))
            );
        }
        let gesture = tree.text_edit(id).unwrap().selection_gesture().unwrap();
        assert_eq!(gesture.anchor.start, 1);
        tree.set_text_authoritative(id, "é").unwrap();
        assert!(tree.text_edit(id).unwrap().selection_gesture().is_none());
        cache.refresh_editor(&mut tree, id, id).unwrap();
        let before = tree.text_edit(id).unwrap();
        let revision = before.doc_revision();
        let selection = before.visual_selection();
        tree.text_edits[id].selection_gesture = Some(gesture);
        let target = position(&tree, &mut cache, 0);
        tree.extend_text_selection(id, pointer, id, target);
        tree.refresh_text_selection_point(id, pointer, target);
        assert!(!tree.tick_text_selection_scroll(1.0 / 60.0));
        let after = tree.text_edit(id).unwrap();
        assert_eq!(after.draft(), "é");
        assert_eq!(after.visual_selection(), selection);
        assert_eq!(after.doc_revision(), revision);
        assert!(after.selection_gesture().is_none());
        assert!(tree.pending_actions().is_empty());
    }
}
