use std::ops::Range;

use fret_render::Rect;
use unicode_segmentation::UnicodeSegmentation;

use super::{
    Composition, TextEditState, TextLayoutCache,
    edit::{LINE_BREAKS, single_line_text},
    history::{EditKind, EditSelection},
};
use crate::{
    NodeId, UiTree,
    behaviors::Interaction,
    input::{ChangeReason, ChangeSource, CommitPolicy},
    tree::{accessors, records},
};

/// A half-open range of UTF-16 code units. Splitting a surrogate pair is invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utf16Range {
    pub start: usize,
    pub end: usize,
}

impl Utf16Range {
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) enum ImeCommitState {
    #[default]
    Idle,
    Pending,
    Retired,
}

records! {
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    /// Host input method purpose for the focused editor.
    pub enum ImePurpose { #[default] Normal, Password, Number, Decimal, Email, Url, Phone, Search }
    #[derive(Clone, PartialEq)]
    /// Host IME state with a candidate area in surface-local logical pixels.
    pub struct ImeQuery {
        pub node: NodeId, pub purpose: ImePurpose, pub cursor_area: Rect,
        pub marked_range_utf16: Option<Utf16Range>,
    }
}

impl TextEditState {
    pub(super) fn bump_ime_epoch(&mut self) {
        self.ime_epoch = self.ime_epoch.saturating_add(1);
        self.ime_commit = ImeCommitState::Idle;
    }

    pub(super) fn retire_ime_commit(&mut self) {
        self.ime_epoch = self.ime_epoch.saturating_add(1);
        self.ime_commit = ImeCommitState::Retired;
    }

    pub(super) fn finish_pending_ime(&mut self) {
        if self.ime_commit == ImeCommitState::Pending {
            self.ime_commit = ImeCommitState::Idle;
        }
    }

    fn clear_mark(&mut self) -> bool {
        let Some(mark) = self.composition.take() else {
            return false;
        };
        self.replace(mark.marked, &mark.replaced);
        self.restore_selection(mark.selection);
        true
    }

    pub(super) fn commit_mark(&mut self, replacement: Option<&str>) -> bool {
        let Some(mark) = self.composition.take() else {
            return false;
        };
        let text = replacement.unwrap_or(&self.draft[mark.marked.clone()]);
        let after = EditSelection::at(mark.marked.start + text.len());
        let changed = self.history.record(
            mark.marked.start,
            &mark.replaced,
            text,
            [mark.selection, after],
            EditKind::Isolated,
        );
        if let Some(text) = replacement {
            self.replace(mark.marked, text);
        } else {
            self.restore_selection(after);
        }
        changed
    }
}

impl UiTree {
    /// Sets or clears the composition. The cursor range is UTF-16 relative to `text`.
    pub(crate) fn preedit_text(
        &mut self,
        root: NodeId,
        id: NodeId,
        text: &str,
        selected: Option<Utf16Range>,
    ) -> bool {
        if text.is_empty() {
            return self.clear_preedit(root, id, true);
        }
        if !self.can_interact_in(root, id, Interaction::Edit) {
            return false;
        }
        let Some(edit) = self.text_edits.get_mut(id).filter(|edit| edit.is_editing()) else {
            return false;
        };
        let sanitized = single_line_text(edit, text);
        let selected = selected.and_then(|range| {
            let range = byte_range(text, range)?;
            let offset = |byte| {
                text[..byte]
                    .chars()
                    .filter(|ch| !LINE_BREAKS.contains(ch))
                    .map(char::len_utf8)
                    .sum::<usize>()
            };
            Some(if sanitized.len() == text.len() {
                range
            } else {
                offset(range.start)..offset(range.end)
            })
        });
        if sanitized.is_empty() {
            return self.clear_preedit(root, id, true);
        }
        let span = edit.marked_range().unwrap_or_else(|| edit.selection());
        let text = edit.limit_replacement(&span, &sanitized);
        if text.is_empty() {
            self.clear_preedit(root, id, true);
            return true;
        }
        edit.ime_commit = ImeCommitState::Idle;
        let mut mark = edit.composition.take().unwrap_or_else(|| {
            edit.history.stop_coalescing();
            let marked = span;
            let replaced = edit.draft[marked.clone()].to_owned();
            Composition {
                marked,
                replaced,
                selection: edit.selection_state(),
            }
        });
        let start = mark.marked.start;
        edit.replace(mark.marked, text);
        mark.marked = start..start + text.len();
        if let Some(range) = selected {
            edit.selection = [
                start + range.start.min(text.len()),
                start + range.end.min(text.len()),
            ];
        }
        edit.composition = Some(mark);
        self.sync_text_draft(id);
        true
    }

    pub(crate) fn blur_editor_ime(&mut self, root: NodeId, id: NodeId) {
        let _ = self.cancel_preedit(root, id);
        let secret = self.secret_text(id);
        if let Some(edit) = self.text_edits.get_mut(id) {
            edit.reset_reveal();
            edit.history.stop_coalescing();
            if secret {
                edit.history.clear();
            }
        }
    }

    pub(crate) fn cancel_preedit(&mut self, root: NodeId, id: NodeId) -> bool {
        self.clear_preedit(root, id, false)
    }

    fn clear_preedit(&mut self, root: NodeId, id: NodeId, pending_commit: bool) -> bool {
        if !self.can_interact_in(root, id, Interaction::Edit) {
            return false;
        }
        let Some(edit) = self.text_edits.get_mut(id).filter(|edit| edit.is_editing()) else {
            return false;
        };
        let cleared = edit.clear_mark();
        if pending_commit && cleared {
            edit.ime_commit = ImeCommitState::Pending;
        } else if !pending_commit && (cleared || edit.ime_commit == ImeCommitState::Pending) {
            edit.bump_ime_epoch();
        }
        if cleared {
            edit.history.stop_coalescing();
            self.sync_text_draft(id);
        }
        cleared
    }

    pub(crate) fn commit_text(
        &mut self,
        root: NodeId,
        id: NodeId,
        text: &str,
        source: ChangeSource,
    ) -> bool {
        let Some(edit) = self
            .active_text_edit(id)
            .filter(|edit| edit.ime_commit != ImeCommitState::Retired)
        else {
            return false;
        };
        let range = edit.marked_range().unwrap_or_else(|| edit.selection());
        let kind = if edit.ime_commit == ImeCommitState::Pending
            || text.graphemes(true).nth(1).is_some()
        {
            EditKind::Isolated
        } else {
            EditKind::Typing
        };
        self.replace_draft(root, id, range, text, source, kind)
    }

    accessors! {
        /// Identifies the current IME generation for an editor. Native hosts reject payloads from a retired generation.
        pub fn text_ime_epoch(&self, id: NodeId) -> Option<u64> = self.text_edit(id).map(|edit| edit.ime_epoch);
        /// Retires the marked text and any pending commit when the native input method ends its session.
        pub fn discard_text_preedit(&mut self, root: NodeId, id: NodeId) -> bool = self.cancel_preedit(root, id);
        /// Admits commit-only payloads from a newly enabled native input method.
        pub fn resume_text_ime(&mut self, root: NodeId, id: NodeId) -> () = {
            if self.focused() == Some(id) && self.window_has_focus(root)
                && self.can_interact_in(root, id, Interaction::Edit)
                && let Some(edit) = self.text_edits.get_mut(id)
                && edit.ime_commit == ImeCommitState::Retired
            {
                edit.ime_commit = ImeCommitState::Idle;
            }
        };
        /// Returns the focused editor's candidate area using the current layout.
        pub fn ime_query(&self, root: NodeId, text: &mut TextLayoutCache) -> Option<ImeQuery> = {
            if !self.window_has_focus(root) { return None; }
            let node = self.focused()?;
            if !self.can_interact_in(root, node, Interaction::Edit) { return None; }
            let edit = self.active_text_edit(node)?;
            let view = text.editor_view(self, root, node)?;
            let marked = edit.marked_range();
            let caret = edit.caret();
            let world = self.node_to_surface(node)?;
            let candidate = edit.range_bounds(&view.geometry, marked.clone().unwrap_or(caret..caret))
                .translated(view.origin);
            let content_clip = self.text_snap(node).map_or(view.content, |snap| snap.rect(view.content));
            let area = clip_cursor_area(world.bounds(candidate)?, world.bounds(content_clip)?);
            let mut cursor_area = self.clip_in_surface(node).map_or_else(
                || Rect::new(area.x, area.y, 0.0, 0.0),
                |clip| clip_cursor_area(area, clip),
            );
            cursor_area.height = cursor_area.height.max(1.0);
            let purpose = if self.secret_text(node) { ImePurpose::Password }
                else { edit.config().map_or(ImePurpose::Normal, |config| config.ime_purpose) };
            Some(ImeQuery { node, purpose, cursor_area, marked_range_utf16: marked.map(|range| edit.to_utf16(range)) })
        };
        pub fn selected_range_utf16(&self, id: NodeId) -> Option<Utf16Range> = {
            let edit = self.text_edit(id)?;
            Some(edit.to_utf16(edit.selection()))
        };
        pub fn marked_range_utf16(&self, id: NodeId) -> Option<Utf16Range> = {
            let edit = self.text_edit(id)?;
            Some(edit.to_utf16(edit.marked_range()?))
        };
        pub fn text_for_range_utf16(&self, id: NodeId, range: Utf16Range) -> Option<&str> = {
            if self.secret_text(id) { return None; }
            let edit = self.text_edit(id)?;
            edit.draft.get(edit.utf16_byte_range(range)?)
        };
        /// Returns a UTF-16 caret index at a surface-space point using the current layout.
        pub fn char_index_for_point_utf16(&self, id: NodeId, point: [f32; 2], text: &mut TextLayoutCache) -> Option<usize> = {
            let edit = self.text_edit(id)?;
            let view = text.editor_view(self, self.interaction_root(id), id)?;
            let point = self.parley_point(id, point, view.origin, view.geometry.layout.scale())?;
            let caret = edit.caret_at(&view.geometry, point);
            Some(edit.utf16_offset(caret.byte))
        };
        /// Sets the anchor and focus in UTF-16 order, including backwards selections.
        #[must_use]
        pub fn set_text_selection_utf16(&mut self, id: NodeId, selection: [usize; 2]) -> bool =
            self.set_visual_text_selection_utf16(id, selection.map(|index| (index, Default::default())));
        /// Sets UTF-16 selection endpoints while preserving their visual positions at line and run boundaries.
        #[must_use]
        pub fn set_visual_text_selection_utf16(&mut self, id: NodeId, [(anchor, anchor_affinity), (focus, focus_affinity)]: [(usize, super::Affinity); 2]) -> bool = {
            let range = Utf16Range::new(anchor.min(focus), anchor.max(focus));
            let Some(bytes) = self.text_edit(id).and_then(|edit| edit.utf16_byte_range(range)) else { return false; };
            let [anchor, focus] = if anchor <= focus { [bytes.start, bytes.end] } else { [bytes.end, bytes.start] };
            self.set_visual_selection(id, [
                super::geometry::Caret { byte: anchor, affinity: anchor_affinity },
                super::geometry::Caret { byte: focus, affinity: focus_affinity },
            ], None);
            true
        };
        #[must_use]
        pub fn replace_text_in_range_utf16(&mut self, root: NodeId, id: NodeId, range: Utf16Range, text: &str, source: ChangeSource) -> bool = {
            let range = self.active_text_edit(id).and_then(|edit| {
                edit.utf16_byte_range(range).filter(|range| edit.marked_range()
                    .is_none_or(|marked| source == ChangeSource::Keyboard && marked == *range))
            });
            range.is_some_and(|range| self.replace_draft(root, id, range, text, source, EditKind::Isolated))
        };
        /// Returns surface-space geometry for a UTF-16 range using the current layout.
        pub fn bounds_for_range_utf16(&self, id: NodeId, range: Utf16Range, text: &mut TextLayoutCache) -> Option<Rect> = {
            let edit = self.text_edit(id)?;
            let bytes = edit.utf16_byte_range(range)?;
            let view = text.editor_view(self, self.interaction_root(id), id)?;
            let area = edit.range_bounds(&view.geometry, bytes).translated(view.origin);
            self.node_to_surface(id)?.bounds(area)
        };
    }

    /// Applies a native accessibility text edit through the same binding commit path as IME.
    #[must_use]
    pub fn edit_semantic_text_utf16(
        &mut self,
        root: NodeId,
        id: NodeId,
        range: Utf16Range,
        replacement: &str,
    ) -> bool {
        use crate::semantics::SemanticsActions as A;
        if !self.semantic_action_allowed(root, id, A::EDIT_TEXT) {
            return false;
        }
        let Some(range) = self
            .text_edit(id)
            .filter(|edit| !edit.composing())
            .and_then(|edit| edit.utf16_byte_range(range))
        else {
            return false;
        };
        let source = ChangeSource::Programmatic;
        if !self.begin_text(root, id)
            || !self.replace_draft(root, id, range, replacement, source, EditKind::Isolated)
        {
            return false;
        }
        let commit = self
            .write_binding(id, "value")
            .map_or(CommitPolicy::Blur, |binding| binding.commit);
        let reason = if commit == CommitPolicy::Blur {
            ChangeReason::Blur
        } else {
            ChangeReason::Typing
        };
        self.finish_text(id, Some(commit), source, reason);
        if self.focused() == Some(id) {
            self.focus_text(root, id);
        }
        true
    }
}

pub(super) fn byte_range(text: &str, range: Utf16Range) -> Option<Range<usize>> {
    let (mut start, mut units) = (None, 0);
    for (byte, ch) in text.char_indices().chain([(text.len(), '\0')]) {
        if units == range.start {
            start = Some(byte);
        }
        if units >= range.end {
            return (units == range.end).then_some(start?..byte);
        }
        units += ch.len_utf16();
    }
    None
}
accessors! {
    fn clip_cursor_area(rect: Rect, clip: Rect) -> Rect = {
        let axis = |start: f32, length: f32, lower: f32, upper: f32| {
            if start >= lower && start + length <= upper { return (start, length); }
            let clipped_start = start.max(lower).min(upper);
            (clipped_start, ((start + length).min(upper) - clipped_start).max(0.0))
        };
        let (x, width) = axis(rect.x, rect.width, clip.x, clip.x + clip.width);
        let (y, height) = axis(rect.y, rect.height, clip.y, clip.y + clip.height);
        Rect::new(x, y, width, height)
    };
}
