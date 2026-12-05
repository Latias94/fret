use std::{borrow::Cow, ops::Range};

use fret_render::{Color, DrawList, Rect};
use parley::{Affinity, BaseDirection, BoundingBox, Cursor, Selection};
use smol_str::{SmolStr, format_smolstr};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use super::{
    SecretBaseline, TextDirection, TextEditConfig, TextEditState, TextStyle, Utf16Range,
    bidi::paragraph_direction_at,
    geometry::{Caret, EditGeometry, EditViewport},
    history::{EditKind, EditSelection, HistoryDirection},
    ime::{ImeCommitState, byte_range},
    paint_mark,
};
use crate::{
    DirtyFlags, EventKind, NodeId, NodeKind, UiTree,
    behaviors::Interaction,
    input::{
        ChangeReason, ChangeSource, CommitPolicy, EditMode, EditPhase, KeyCode, KeyStroke,
        Modifiers, NavDirection, ShortcutPlatform,
    },
    semantics::SemanticsFlags,
    tree::accessors,
    value::{UiValue, update},
};

impl TextEditState {
    pub(crate) fn sync(&mut self, text: SmolStr) -> bool {
        if let Some(original) = &mut self.original {
            original.clone_from(&text);
        }
        let replaced = self.draft != text;
        let composition = self.composition.take();
        let had_composition = composition.is_some();
        if !replaced && !had_composition && self.ime_commit != ImeCommitState::Pending {
            return false;
        }
        let mut selection = self.selection_state();
        if let Some(composition) = composition {
            selection = composition.selection;
            self.retire_ime_commit();
        } else if self.ime_commit == ImeCommitState::Pending {
            self.retire_ime_commit();
        }
        if self.is_editing() {
            selection.bytes = selection.bytes.map(|byte| text.floor_char_boundary(byte));
        } else {
            selection = EditSelection::at(text.len());
        }
        self.restore_selection(selection);
        if replaced || had_composition {
            self.history.clear();
        }
        if replaced {
            self.content_revision = self.content_revision.saturating_add(1);
            self.draft = text;
        }
        self.invalidate_geometry();
        true
    }

    accessors! {
        pub(crate) fn invalidate_geometry(&mut self) -> () = {
            self.viewport.geometry = None;
            self.viewport.last_reveal = None;
        };
        pub(super) fn reset_reveal(&mut self) -> () = { self.viewport.last_reveal = None; };
        /// Opaque, monotonically increasing revision of the actual draft content.
        pub fn content_revision(&self) -> u64 = self.content_revision;
        /// Records the current content for later equality checks without exporting it.
        pub fn mark_secret_baseline(&mut self) -> () = { self.secret_baseline = Some(SecretBaseline(self.draft.clone())); };
        /// Returns whether the current content equals the recorded baseline.
        pub fn matches_secret_baseline(&self) -> bool = self.secret_baseline.as_ref().is_some_and(|baseline| baseline.0 == self.draft);
        pub fn draft(&self) -> &str = self.draft.as_str();
        pub fn config(&self) -> Option<TextEditConfig> = self.config;
        pub fn is_editing(&self) -> bool = self.original.is_some();
        pub(crate) fn has_edit_baseline(&self, text: &str) -> bool = self.original.as_deref() == Some(text);
        pub fn caret(&self) -> usize = self.selection[1];
        pub fn caret_utf16(&self) -> usize = self.utf16_offset(self.caret());
        pub fn selection(&self) -> Range<usize> = self.selection[0].min(self.caret())..self.selection[0].max(self.caret());
        pub(crate) fn composing(&self) -> bool = self.composition.is_some();
        pub(super) fn marked_range(&self) -> Option<Range<usize>> = Some(self.composition.as_ref()?.marked.clone());
        pub(super) fn utf16_byte_range(&self, range: Utf16Range) -> Option<Range<usize>> = byte_range(&self.draft, range);
        pub(super) fn utf16_offset(&self, byte: usize) -> usize = self.draft[..byte].encode_utf16().count();
        pub(super) fn to_utf16(&self, range: Range<usize>) -> Utf16Range = Utf16Range::new(self.utf16_offset(range.start), self.utf16_offset(range.end));
        pub(super) fn geometry<T>(&self, f: impl FnOnce(&EditGeometry, [f32; 2]) -> T) -> Option<T> = {
            Some(f(self.viewport.geometry.as_ref()?, self.viewport.edit_scroll))
        };
        pub(super) fn selection_in(&self, geometry: &EditGeometry) -> Selection = geometry.selection(self.selection, self.affinity);
    }

    pub(super) fn range_bounds(&self, geometry: &EditGeometry, range: Range<usize>) -> Rect {
        let selection = if range.start == self.caret() && range.is_empty() {
            self.selection_in(geometry).collapse()
        } else {
            geometry.selection([range.start, range.end], [Affinity::Downstream; 2])
        };
        let mut rect = None;
        selection.geometry_with(&geometry.layout, |rect_part, _| {
            rect = Some(rect.map_or(rect_part, |prev: BoundingBox| prev.union(rect_part)));
        });
        rect.map_or_else(
            || geometry.caret_rect(selection.focus()),
            |rect| geometry.rect(rect),
        )
    }

    pub(super) fn caret_at(&self, geometry: &EditGeometry, [x, y]: [f32; 2]) -> Caret {
        let mut caret = geometry.logical(Cursor::from_point(&geometry.layout, x, y));
        caret.byte = grapheme_floor(&self.draft, caret.byte);
        caret
    }
    pub(super) fn selection_state(&self) -> EditSelection {
        EditSelection {
            bytes: self.selection,
            affinity: self.affinity,
        }
    }
    pub(super) fn restore_selection(&mut self, selection: EditSelection) {
        self.selection = selection.bytes;
        self.affinity = selection.affinity;
        self.preferred_x = None;
    }
    pub(super) fn replace(&mut self, range: Range<usize>, text: &str) {
        let caret = EditSelection::at(range.start + text.len());
        if replace_text(&mut self.draft, range, text) {
            self.content_revision = self.content_revision.saturating_add(1);
            self.invalidate_geometry();
        }
        self.restore_selection(caret);
    }

    fn replace_recorded(&mut self, range: Range<usize>, text: &str, kind: EditKind) -> bool {
        let selection = [
            self.selection_state(),
            EditSelection::at(range.start + text.len()),
        ];
        let changed = self.history.record(
            range.start,
            &self.draft[range.clone()],
            text,
            selection,
            kind,
        );
        self.replace(range, text);
        changed
    }

    pub(super) fn limit_replacement<'a>(&self, range: &Range<usize>, text: &'a str) -> &'a str {
        let Some(maximum) = self.config.and_then(|config| config.max_length) else {
            return text;
        };
        let retained = self.draft[..range.start]
            .chars()
            .chain(self.draft[range.end..].chars())
            .take(maximum)
            .count();
        let end = text
            .char_indices()
            .nth(maximum - retained)
            .map_or(text.len(), |(byte, _)| byte);
        &text[..end]
    }

    fn replay_history(&mut self, direction: HistoryDirection) -> Option<bool> {
        let (range, text, selection) = self.history.step(direction)?;
        let changed = replace_text(&mut self.draft, range, text);
        if changed {
            self.content_revision = self.content_revision.saturating_add(1);
            self.invalidate_geometry();
        }
        self.restore_selection(selection);
        Some(changed)
    }
    pub(super) fn project_scroll(&self, geometry: &EditGeometry, reveal: bool) -> [f32; 2] {
        if reveal {
            geometry.reveal(
                self.selection_in(geometry).focus(),
                self.viewport.edit_scroll,
            )
        } else {
            [0.0; 2]
        }
    }

    pub(super) fn set_geometry(&mut self, geometry: EditGeometry, scroll: [f32; 2]) {
        self.viewport.geometry = Some(geometry);
        self.viewport.edit_scroll = scroll;
    }

    pub(super) fn caret_to_reveal(&mut self, origin: [f32; 2]) -> Option<Rect> {
        let geometry = self.viewport.geometry.as_ref()?;
        let caret = geometry
            .caret_rect(self.selection_in(geometry).focus())
            .translated(origin);
        let stamp = (caret, self.selection, self.affinity);
        (self.viewport.last_reveal.replace(stamp) != Some(stamp)).then_some(caret)
    }
    pub(super) fn paint(
        &self,
        (geometry, origin): (&EditGeometry, [f32; 2]),
        (caret_color, selection_color): (Color, Color),
        caret_visible: bool,
        out: &mut DrawList,
    ) {
        let rect = |box_| geometry.rect(box_).translated(origin);
        let selection = self.selection_in(geometry);
        if selection_color.a > 0.0 {
            selection.geometry_with(&geometry.layout, |r, _| {
                paint_mark(out, rect(r), selection_color);
            });
        }
        if caret_color.a > 0.0
            && let Some(mark) = &self.composition
        {
            geometry
                .selection(
                    [mark.marked.start, mark.marked.end],
                    [Affinity::Downstream; 2],
                )
                .geometry_with(&geometry.layout, |r, _| {
                    let mut r = rect(r);
                    r.y += r.height - 1.0;
                    r.height = 1.0;
                    paint_mark(out, r, caret_color);
                });
        }
        if caret_visible && caret_color.a > 0.0 && selection.is_collapsed() {
            paint_mark(
                out,
                geometry.caret_rect(selection.focus()).translated(origin),
                caret_color,
            );
        }
    }
}

impl UiTree {
    /// Records the masked editor's current content as its opaque baseline.
    pub fn mark_secret_baseline(&mut self, id: NodeId) -> bool {
        if !self.secret_text(id) {
            return false;
        }
        let Some(edit) = self.text_edits.get_mut(id) else {
            return false;
        };
        edit.mark_secret_baseline();
        true
    }

    /// Sets the hint painted when an input's draft is empty. Assistive technology reads the same hint.
    pub fn set_text_placeholder(&mut self, id: NodeId, hint: Option<SmolStr>) -> bool {
        let hint = hint.filter(|s| !s.is_empty());
        let current = self.authored_semantics(id);
        if !matches!(self.kind(id), Some(NodeKind::Text(_)))
            || current.and_then(|s| s.placeholder.as_ref()) == hint.as_ref()
        {
            return false;
        }
        let mut semantics = current.cloned().unwrap_or_default();
        semantics.placeholder = hint;
        self.set_semantics(id, (semantics != Default::default()).then_some(semantics));
        true
    }

    accessors! {
        /// Enables editing on focus for a plain-text node.
        pub fn set_text_input(&mut self, id: NodeId, config: Option<TextEditConfig>) -> () = {
            if self.text_edit(id).and_then(TextEditState::config) == config { return; }
            if config.is_some() && !matches!(self.kind(id), Some(NodeKind::Text(_))) { return; }
            if self.is_text_input(id) { let _ = self.cancel_text_editing(id); }
            if config.is_some() {
                let Some(edit) = self.text_state_mut(id) else { return; };
                edit.config = config;
                edit.viewport = EditViewport::default();
            } else if let Some(edit) = self.text_edits.get_mut(id).filter(|edit| edit.selectable) {
                edit.config = None;
            } else {
                self.text_edits.remove(id);
            }
            self.refresh_text_pseudo(id);
            if config.is_some() && self.focused() == Some(id) { self.focus_text(self.interaction_root(id), id); }
            self.mark_dirty(id, DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::A11Y);
        };
        pub(super) fn text_state_mut(&mut self, id: NodeId) -> Option<&mut TextEditState> = {
            let text = match self.kinds.get(id)? {
                NodeKind::Text(text) => text,
                NodeKind::RichText(rich) => &rich.text,
                _ => return None,
            };
            Some(self.text_edits.entry(id)?.or_insert_with(|| TextEditState {
                draft: text.clone(), selection: [text.len(); 2], ..Default::default()
            }))
        };
        #[must_use]
        pub fn cancel_text_editing(&mut self, id: NodeId) -> bool = self.finish_text(id, None, ChangeSource::Programmatic, ChangeReason::Programmatic);
        pub(crate) fn cancel_text_edits_in(&mut self, root: NodeId) -> () = {
            if self.text_edits.is_empty() { return; }
            let mut pending: smallvec::SmallVec<[_; 16]> = smallvec::smallvec![root];
            while let Some(id) = pending.pop() {
                let _ = self.cancel_text_editing(id);
                pending.extend(self.inline_children(id));
            }
        };
        pub(crate) fn is_text_input(&self, id: NodeId) -> bool = self.text_edit(id).is_some_and(|edit| edit.config.is_some());
        pub(crate) fn focus_text(&mut self, root: NodeId, id: NodeId) -> bool = {
            let editing = self.is_text_input(id) && self.begin_text(root, id);
            if editing { self.resume_text_ime(root, id); }
            editing
        };
    }
    pub fn set_text_editing(&mut self, id: NodeId, editing: bool) {
        if !editing {
            let source = self.active_input_device().source();
            self.finish_text(id, Some(CommitPolicy::Blur), source, ChangeReason::Blur);
        } else {
            self.begin_text(self.interaction_root(id), id);
        }
    }
    pub(crate) fn blur_text(&mut self, id: NodeId, source: ChangeSource) {
        self.finish_text(id, Some(CommitPolicy::Blur), source, ChangeReason::Blur);
        let secret = self.secret_text(id);
        if let Some(edit) = self.text_edits.get_mut(id) {
            edit.reset_reveal();
            if secret {
                edit.history.clear();
            }
        }
        self.deselect_blurred_text(id);
    }

    fn deselect_blurred_text(&mut self, id: NodeId) {
        let Some(edit) = self.text_edits.get_mut(id) else {
            return;
        };
        edit.selection_gesture = None;
        if edit
            .config
            .is_none_or(|config| config.deselect_on_focus_loss)
            && !edit.selection().is_empty()
        {
            let caret = edit.visual_selection()[1];
            self.set_visual_selection(id, [caret; 2], None);
        }
    }

    pub(crate) fn select_text_on_focus(&mut self, id: NodeId) {
        if let Some(edit) = self.selection_edit(id)
            && edit.config.is_some_and(|config| config.select_all_on_focus)
            && !edit.composing()
        {
            self.set_text_selection(id, [0, edit.draft.len()]);
        }
    }

    pub(crate) fn finish_text(
        &mut self,
        id: NodeId,
        commit: Option<CommitPolicy>,
        source: ChangeSource,
        reason: ChangeReason,
    ) -> bool {
        let binding = self.write_binding(id, "value");
        let discard = commit.is_none()
            || commit == Some(CommitPolicy::Blur)
                && binding.is_some_and(|b| b.commit == CommitPolicy::Enter);
        let Some(edit) = self.text_edits.get_mut(id) else {
            return false;
        };
        if !edit.is_editing() {
            if commit.is_none() {
                edit.history.clear();
            }
            return false;
        }
        if !discard && edit.commit_mark(None) {
            self.publish_text_change(id, source, ChangeReason::ImeCommit);
        }
        let edit = &mut self.text_edits[id];
        let Some(original) = edit.original.take() else {
            return false;
        };
        let changed = edit.draft != original;
        if discard {
            edit.sync(original);
        }
        edit.history.stop_coalescing();
        edit.reset_reveal();
        edit.finish_pending_ime();
        let enabled = edit.config.is_some() || edit.selectable;
        let published = std::mem::take(&mut edit.published);
        self.sync_text_draft(id);
        if let Some(binding) = binding.filter(|b| published || changed && commit == Some(b.commit))
        {
            let phase = if discard {
                EditPhase::Cancel
            } else {
                EditPhase::Commit
            };
            let draft = self.text_edits[id].draft.clone();
            self.text_action(id, binding, phase, source, reason, draft);
        }
        if !enabled {
            self.text_edits.remove(id);
        }
        self.finished_editing.insert(id);
        self.reset_key_chord();
        true
    }

    pub(crate) fn cancel_text_draft(&mut self, id: NodeId, source: ChangeSource) -> bool {
        if source == ChangeSource::Keyboard
            && self
                .active_text_edit(id)
                .and_then(TextEditState::config)
                .is_some_and(|config| config.clear_on_escape)
            && self.clear_text(self.interaction_root(id), id, source)
        {
            return true;
        }
        let pending = self.active_text_edit(id).is_some_and(|edit| {
            edit.published
                || edit
                    .original
                    .as_ref()
                    .is_some_and(|text| *text != edit.draft)
        });
        pending && self.finish_text(id, None, source, ChangeReason::Escape)
    }

    pub(crate) fn clear_linked_text(&mut self, control: NodeId, source: ChangeSource) -> bool {
        let Some(id) = self
            .text_clear_target(control)
            .filter(|&id| self.is_text_input(id))
        else {
            return false;
        };
        let root = self.interaction_root(control);
        if !self.can_interact_in(root, control, Interaction::Activate)
            || !self.can_interact_in(root, id, Interaction::Edit)
            || !self.set_focus_in(root, id)
        {
            return false;
        }
        self.clear_text(root, id, source);
        true
    }

    fn clear_text(&mut self, root: NodeId, id: NodeId, source: ChangeSource) -> bool {
        let Some(edit) = self
            .active_text_edit(id)
            .filter(|edit| !edit.composing() && !edit.draft.is_empty())
        else {
            return false;
        };
        self.replace_draft(
            root,
            id,
            0..edit.draft.len(),
            "",
            source,
            EditKind::Isolated,
        )
    }

    accessors! {
        pub(super) fn begin_text(&mut self, root: NodeId, id: NodeId) -> bool = {
            if !matches!(self.kind(id), Some(NodeKind::Text(_))) || !self.can_interact_in(root, id, Interaction::Edit) { return false; }
            let Some(edit) = self.text_state_mut(id) else { return false; };
            if edit.selectable && edit.config.is_none() { return false; }
            if !edit.is_editing() {
                edit.original = Some(edit.draft.clone());
                edit.reset_reveal();
                self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::A11Y);
            }
            true
        };
        fn text_action(&mut self, id: NodeId, binding: crate::WriteBinding, phase: EditPhase, source: ChangeSource, reason: ChangeReason, text: SmolStr) -> () =
            self.emit_path_edit_with_reason(id, binding.path, EditMode::Absolute(UiValue::Str(text.into())), phase, source, reason);
    }
    fn publish_text_change(&mut self, id: NodeId, source: ChangeSource, reason: ChangeReason) {
        use CommitPolicy::{Change, Session};
        if let Some(binding) = self.write_binding(id, "value") {
            let edit = &mut self.text_edits[id];
            match binding.commit {
                Change => {
                    let draft = edit.draft.clone();
                    edit.original = Some(draft.clone());
                    self.text_action(id, binding, EditPhase::Commit, source, reason, draft);
                }
                Session => {
                    let draft = edit.draft.clone();
                    if !std::mem::replace(&mut edit.published, true)
                        && let Some(base) = edit.original.clone()
                    {
                        self.text_action(id, binding, EditPhase::Begin, source, reason, base);
                    }
                    self.text_action(id, binding, EditPhase::Live, source, reason, draft);
                }
                _ => {}
            }
        }
        let _ = self.emit_cue(
            id,
            crate::CueTrigger::ValueChange,
            source,
            crate::SeatId::PRIMARY,
            self.center(id),
        );
    }
    pub(crate) fn sync_text_draft(&mut self, id: NodeId) {
        let text = self.text_edits[id].draft.clone();
        let changed = update(&mut self.kinds[id], NodeKind::Text(text));
        let mut dirty = DirtyFlags::PAINT | DirtyFlags::A11Y;
        dirty.set(DirtyFlags::LAYOUT, changed);
        self.mark_dirty(id, dirty);
        self.reset_caret_blink(id);
    }

    pub(super) fn replace_draft(
        &mut self,
        root: NodeId,
        id: NodeId,
        range: Range<usize>,
        text: &str,
        source: ChangeSource,
        kind: EditKind,
    ) -> bool {
        if !self.can_interact_in(root, id, Interaction::Edit) {
            return false;
        }
        let Some(edit) = self.text_edits.get_mut(id).filter(|edit| edit.is_editing()) else {
            return false;
        };
        let text = single_line_text(edit, text);
        let text = edit.limit_replacement(&range, &text);
        let reason = if edit.composing() || edit.ime_commit == ImeCommitState::Pending {
            ChangeReason::ImeCommit
        } else {
            ChangeReason::Typing
        };
        let changed = match edit.marked_range() {
            Some(marked) if marked == range => edit.commit_mark(Some(text)),
            Some(_) => return false,
            None => edit.replace_recorded(range, text, kind),
        };
        edit.finish_pending_ime();
        self.sync_text_draft(id);
        if changed {
            self.publish_text_change(id, source, reason);
        }
        true
    }

    accessors! {
        pub fn text_commit_is_ime(&self, id: NodeId) -> bool = self.active_text_edit(id)
            .is_some_and(|edit| edit.composing() || edit.ime_commit == ImeCommitState::Pending);
        pub(super) fn active_text_edit(&self, id: NodeId) -> Option<&TextEditState> = self.text_edit(id).filter(|edit| edit.is_editing());
        pub(crate) fn selection_edit(&self, id: NodeId) -> Option<&TextEditState> = self.text_edit(id).filter(|edit|
            edit.is_editing() || edit.selectable || edit.config.is_some() && self.has_presentation_flag(id, SemanticsFlags::READ_ONLY));
        pub(super) fn secret_text(&self, id: NodeId) -> bool = self.text_presentation(id).is_masked();
        fn clipboard_selection(&self, root: NodeId) -> Option<(NodeId, Range<usize>, &str)> = {
            let id = self.focused()?;
            if !self.can_interact_in(root, id, Interaction::Read) { return None; }
            let edit = self.selection_edit(id).filter(|edit| !edit.composing())?;
            let range = edit.selection();
            if range.is_empty() || self.secret_text(id) { return None; }
            Some((id, range.clone(), edit.draft.get(range)?))
        };
        /// Borrows selected text without exporting secrets or active preedit.
        pub fn copy_selection(&self, root: NodeId) -> Option<&str> = self.clipboard_selection(root).map(|(_, _, text)| text);
        /// Cuts the selection through the binding commit path when copying is allowed.
        pub fn cut_selection(&mut self, root: NodeId, source: ChangeSource) -> Option<String> = {
            let (id, range, text) = self.clipboard_selection(root)?;
            self.active_text_edit(id)?;
            let text = text.to_owned();
            self.replace_draft(root, id, range, "", source, EditKind::Isolated).then_some(text)
        };
        /// Replaces the focused selection, including in password editors, outside preedit.
        #[must_use]
        pub fn paste_text(&mut self, root: NodeId, text: &str, source: ChangeSource) -> bool = {
            let Some(id) = self.focused() else { return false; };
            let Some(edit) = self.active_text_edit(id).filter(|edit| !edit.composing()) else { return false; };
            let range = edit.selection();
            self.replace_draft(root, id, range, text, source, EditKind::Isolated)
        };
        /// Fulfils a middle-button primary-selection request for the same focused editor.
        #[must_use]
        pub fn paste_primary_selection(&mut self, root: NodeId, id: NodeId, text: &str) -> bool = {
            if self.focused() != Some(id) || !self.window_has_focus(root)
                || !self.text_edit(id).and_then(TextEditState::config).is_some_and(|config| config.middle_mouse_paste)
            {
                return false;
            }
            self.paste_text(root, text, ChangeSource::Mouse)
        };
        pub(super) fn set_text_selection(&mut self, id: NodeId, selection: [usize; 2]) -> () = {
            self.set_visual_selection(id, selection.map(|byte| Caret { byte, ..Default::default() }), None);
        };
    }

    pub(super) fn parley_point(
        &self,
        id: NodeId,
        point: [f32; 2],
        origin: [f32; 2],
        scale: f32,
    ) -> Option<[f32; 2]> {
        let [x, y] = self.layout_point(id, point)?;
        Some([(x - origin[0]) * scale, (y - origin[1]) * scale])
    }

    pub(super) fn installed_text_point(
        &self,
        id: NodeId,
        point: [f32; 2],
        geometry: &EditGeometry,
        scroll: [f32; 2],
    ) -> Option<[f32; 2]> {
        let origin = self.text_vertical_align(id).origin(
            self.content_bounds(id)?,
            scroll,
            self.text_snap(id),
            geometry.block,
            !geometry.single_line,
        );
        self.parley_point(id, point, origin, geometry.layout.scale())
    }

    pub(super) fn text_caret_at(
        &self,
        id: NodeId,
        edit: &TextEditState,
        point: [f32; 2],
    ) -> Option<Caret> {
        edit.geometry(|geometry, scroll| {
            let point = self.installed_text_point(id, point, geometry, scroll)?;
            Some(edit.caret_at(geometry, point))
        })?
    }
    pub(super) fn set_visual_selection(
        &mut self,
        id: NodeId,
        selection: [Caret; 2],
        preferred_x: Option<f32>,
    ) {
        let edit = &mut self.text_edits[id];
        edit.history.stop_coalescing();
        edit.finish_pending_ime();
        edit.preferred_x = preferred_x;
        if update(&mut edit.selection, selection.map(|p| p.byte))
            | update(&mut edit.affinity, selection.map(|p| p.affinity))
        {
            self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::A11Y);
        }
        self.reset_caret_blink(id);
    }

    pub(crate) fn edit_history_key(
        &mut self,
        root: NodeId,
        id: NodeId,
        stroke: &KeyStroke,
    ) -> bool {
        let Some(direction) = HistoryDirection::from_stroke(stroke, self.shortcut_platform())
        else {
            return false;
        };
        if !self.can_interact_in(root, id, Interaction::Edit) {
            return false;
        }
        let Some(edit) = self
            .text_edits
            .get_mut(id)
            .filter(|edit| edit.is_editing() && !edit.composing())
        else {
            return false;
        };
        edit.finish_pending_ime();
        if let Some(changed) = edit.replay_history(direction) {
            self.sync_text_draft(id);
            if changed {
                self.publish_text_change(id, ChangeSource::Keyboard, ChangeReason::Typing);
            }
        }
        true
    }

    pub(crate) fn edit_text_key(&mut self, root: NodeId, id: NodeId, stroke: &KeyStroke) -> bool {
        use KeyCode::{Backspace, Delete, Enter, NumpadEnter};
        let platform = self.shortcut_platform();
        if let Some(edit) = self.text_edits.get_mut(id) {
            edit.finish_pending_ime();
            if !stroke.modifiers.ctrl
                && !stroke.modifiers.meta
                && matches!(
                    stroke.key,
                    KeyCode::Character(_)
                        | KeyCode::Space
                        | KeyCode::Numpad0
                        | KeyCode::Numpad1
                        | KeyCode::Numpad2
                        | KeyCode::Numpad3
                        | KeyCode::Numpad4
                        | KeyCode::Numpad5
                        | KeyCode::Numpad6
                        | KeyCode::Numpad7
                        | KeyCode::Numpad8
                        | KeyCode::Numpad9
                        | KeyCode::NumpadAdd
                        | KeyCode::NumpadSubtract
                        | KeyCode::NumpadMultiply
                        | KeyCode::NumpadDivide
                        | KeyCode::NumpadDecimal
                )
            {
                edit.ime_commit = ImeCommitState::Idle;
            }
        }
        let Some(edit) = self.selection_edit(id) else {
            return false;
        };
        if stroke.primary_letter_for(platform, b'a') {
            self.set_text_selection(id, [0, edit.draft.len()]);
            return true;
        }
        let cocoa = (platform == ShortcutPlatform::MacOs)
            .then(|| cocoa_editing_key(stroke))
            .flatten();
        let (stroke, hard_line) = cocoa
            .as_ref()
            .map_or((stroke, false), |(key, hard_line)| (key, *hard_line));
        let text = edit.draft();
        let caret = edit.caret();
        let mods = stroke.modifiers;
        let word_modifier = if platform == ShortcutPlatform::MacOs {
            mods.alt && !mods.meta && !mods.ctrl
        } else {
            mods.ctrl && !mods.alt && !mods.meta
        };
        let word = word_modifier && !self.secret_text(id);
        let primary = platform.is_primary(mods);
        let mac_command = platform == ShortcutPlatform::MacOs && primary;
        let mac_paragraph = platform == ShortcutPlatform::MacOs
            && word_modifier
            && edit.config.is_some_and(|config| config.multiline);
        let source = ChangeSource::Keyboard;
        match &stroke.key {
            Enter | NumpadEnter if edit.is_editing() => {
                let config = edit.config.unwrap_or_default();
                let explicit_submit = config.multiline && primary && config.submit_on_primary_enter;
                if config.multiline && !explicit_submit {
                    return !mods.shortcut()
                        && self.replace_draft(
                            root,
                            id,
                            edit.selection(),
                            "\n",
                            source,
                            EditKind::Isolated,
                        );
                }
                if mods.shortcut() && !primary {
                    return false;
                }
                let blur_bound = self
                    .write_binding(id, "value")
                    .is_some_and(|binding| binding.commit == CommitPolicy::Blur);
                let handled = blur_bound && !explicit_submit
                    || self.finish_text(
                        id,
                        Some(if blur_bound {
                            CommitPolicy::Blur
                        } else {
                            CommitPolicy::Enter
                        }),
                        source,
                        ChangeReason::Typing,
                    );
                if handled
                    && self.secret_text(id)
                    && let Some(edit) = self.text_edits.get_mut(id)
                {
                    edit.history.clear();
                }
                let submit = (mods.without_locks() == Modifiers::default() || explicit_submit)
                    && self.trigger(id, &EventKind::Submit, source);
                return handled || submit;
            }
            Backspace | Delete if edit.is_editing() => {
                if mods.shortcut() && !(word_modifier || mac_command) {
                    return false;
                }
                let delete_to_line_edge = mac_command || hard_line;
                let mut range = edit.selection();
                let mut kind = EditKind::Isolated;
                if range.is_empty() {
                    let backwards = stroke.key == Backspace;
                    if !mods.shortcut() && !delete_to_line_edge {
                        kind = if backwards {
                            EditKind::Backspace
                        } else {
                            EditKind::Delete
                        };
                    }
                    let other = if delete_to_line_edge {
                        let end = if backwards {
                            KeyCode::Home
                        } else {
                            KeyCode::End
                        };
                        let boundary = edit.line_edge(&end, hard_line).byte;
                        if hard_line && boundary == caret && text[caret..].starts_with(LINE_BREAKS)
                        {
                            step_text(text, caret, false, false)
                        } else {
                            boundary
                        }
                    } else {
                        step_text(text, caret, backwards, word)
                    };
                    range = other.min(caret)..other.max(caret);
                }
                return self.replace_draft(root, id, range, "", source, kind);
            }
            _ => {}
        }
        if !edit.is_editing()
            && edit.config.is_none()
            && !mods.shift
            && !matches!(
                stroke.key,
                KeyCode::Arrow(NavDirection::Left | NavDirection::Right)
            )
        {
            return false;
        }
        let Some((mut next, preferred_x)) = (match stroke.key {
            KeyCode::Arrow(direction @ (NavDirection::Up | NavDirection::Down))
                if mac_paragraph =>
            {
                Some((
                    paragraph_edge(text, caret, direction == NavDirection::Up),
                    None,
                ))
            }
            _ => {
                let direction = TextStyle::defaulted(self.text_style(id))
                    .resolve(self.layout.direction(id), None, 0.0)
                    .direction;
                edit.movement(
                    stroke,
                    mac_command,
                    word_modifier,
                    word,
                    hard_line,
                    if self.secret_text(id) && direction == TextDirection::Auto {
                        TextDirection::Ltr
                    } else {
                        direction
                    },
                )
            }
        }) else {
            return false;
        };
        next.byte = grapheme_floor(text, next.byte);
        let anchor = if mods.shift {
            edit.visual_selection()[0]
        } else {
            next
        };
        self.set_visual_selection(id, [anchor, next], preferred_x);
        true
    }
}

fn paragraph_edge(text: &str, mut caret: usize, up: bool) -> Caret {
    let byte = if up {
        if text[..caret].ends_with(LINE_BREAKS) {
            caret = step_text(text, caret, true, false);
        }
        text[..caret]
            .char_indices()
            .rfind(|(_, ch)| LINE_BREAKS.contains(ch))
            .map_or(0, |(index, ch)| index + ch.len_utf8())
    } else {
        if text[caret..].starts_with(LINE_BREAKS) {
            caret = step_text(text, caret, false, false);
        }
        text[caret..]
            .find(LINE_BREAKS)
            .map_or(text.len(), |index| caret + index)
    };
    Caret {
        byte,
        affinity: if up {
            Affinity::Downstream
        } else {
            Affinity::Upstream
        },
    }
}

fn cocoa_editing_key(stroke: &KeyStroke) -> Option<(KeyStroke, bool)> {
    use KeyCode::{Arrow, Backspace, Delete, End, Home, PageDown};
    use NavDirection::{Down, Left, Right, Up};

    let mods = stroke.modifiers;
    if !mods.ctrl || mods.alt || mods.meta {
        return None;
    }
    let KeyCode::Character(text) = &stroke.key else {
        return None;
    };
    let [letter] = text.as_bytes() else {
        return None;
    };
    let letter = letter.to_ascii_lowercase();
    let (key, hard_line) = match letter {
        b'a' => (Home, true),
        b'e' => (End, true),
        b'b' => (Arrow(Left), false),
        b'f' => (Arrow(Right), false),
        b'p' => (Arrow(Up), false),
        b'n' => (Arrow(Down), false),
        b'v' => (PageDown, false),
        b'h' if !mods.shift => (Backspace, false),
        b'd' if !mods.shift => (Delete, false),
        b'k' if !mods.shift => (Delete, true),
        _ => return None,
    };
    let modifiers = Modifiers {
        shift: mods.shift,
        ..Modifiers::default()
    };
    Some((KeyStroke::logical(key, modifiers), hard_line))
}

impl TextEditState {
    /// Selection anchor and focus, with their visual affinities.
    pub fn visual_selection(&self) -> [Caret; 2] {
        std::array::from_fn(|i| Caret {
            byte: self.selection[i],
            affinity: self.affinity[i],
        })
    }

    fn movement(
        &self,
        stroke: &KeyStroke,
        command: bool,
        word_modifier: bool,
        word: bool,
        hard_line: bool,
        direction: TextDirection,
    ) -> Option<(Caret, Option<f32>)> {
        use KeyCode::{Arrow, End, Home, PageDown, PageUp};
        use NavDirection::{Down, Left, Right, Up};
        let mods = stroke.modifiers;
        if mods.shortcut()
            && !match stroke.key {
                Home | End => (mods.ctrl ^ mods.meta) && !mods.alt,
                Arrow(Left | Right) => command || word_modifier,
                Arrow(Up | Down) => command,
                _ => false,
            }
        {
            return None;
        }
        let key = match stroke.key {
            Home if mods.ctrl || mods.meta => return Some((Caret::default(), None)),
            End if mods.ctrl || mods.meta => {
                return Some((
                    Caret {
                        byte: self.draft.len(),
                        affinity: Affinity::Upstream,
                    },
                    None,
                ));
            }
            Arrow(Up) if command => return Some((Caret::default(), None)),
            Arrow(Down) if command => {
                return Some((
                    Caret {
                        byte: self.draft.len(),
                        affinity: Affinity::Upstream,
                    },
                    None,
                ));
            }
            Arrow(Left) if command => Home,
            Arrow(Right) if command => End,
            Arrow(_) | Home | End | PageUp | PageDown => stroke.key.clone(),
            _ => return None,
        };
        if matches!(key, Home | End) {
            return Some((self.line_edge(&key, hard_line), None));
        }
        let moved = self.geometry(|g, _| {
            let layout = &g.layout;
            let selection = self.selection_in(g);
            let extend = mods.shift;
            if matches!(key, Arrow(Up | Down) | PageUp | PageDown) {
                let (cursor, x) = self.move_vertically(g, selection, &key, extend);
                return (g.logical(cursor), Some(x));
            }
            let moved = match key {
                Arrow(Left) if word && !g.masked() => {
                    selection.previous_visual_word(layout, extend)
                }
                Arrow(Right) if word && !g.masked() => selection.next_visual_word(layout, extend),
                Arrow(Left) => selection.previous_visual(layout, extend),
                Arrow(Right) => selection.next_visual(layout, extend),
                _ => unreachable!(),
            };
            let mut cursor = moved.focus();
            if let Arrow(direction @ (Left | Right)) = key {
                let step = if direction == Left {
                    Cursor::previous_visual
                } else {
                    Cursor::next_visual
                };
                while g.map.is_some()
                    && (selection.is_collapsed() || extend)
                    && cursor != selection.focus()
                    && g.logical(cursor).byte == self.caret()
                    || !GraphemeCursor::new(g.logical(cursor).byte, self.draft.len(), true)
                        .is_boundary(&self.draft, 0)
                        .unwrap_or(true)
                {
                    let next = step(&cursor, layout);
                    if next == cursor {
                        break;
                    }
                    cursor = next;
                }
            }
            (g.logical(cursor), None)
        });
        Some(moved.unwrap_or_else(|| {
            let caret = self.caret();
            let byte = match key {
                Arrow(dir @ (Left | Right)) => {
                    let rtl =
                        paragraph_direction_at(&self.draft, caret, direction) == BaseDirection::Rtl;
                    let reversed = (dir == Left) != rtl;
                    let range = self.selection();
                    if !mods.shift && !range.is_empty() && !word {
                        if reversed { range.start } else { range.end }
                    } else {
                        step_text(&self.draft, caret, reversed, word)
                    }
                }
                _ => caret,
            };
            (
                Caret {
                    byte,
                    ..Default::default()
                },
                None,
            )
        }))
    }

    fn line_edge(&self, key: &KeyCode, hard: bool) -> Caret {
        let start = *key == KeyCode::Home;
        self.geometry(|geometry, _| {
            let selection = self.selection_in(geometry);
            let layout = &geometry.layout;
            let moved = match (start, hard) {
                (true, true) => selection.hard_line_start(layout, false),
                (true, false) => selection.line_start(layout, false),
                (false, true) => selection.hard_line_end(layout, false),
                (false, false) => selection.line_end(layout, false),
            };
            geometry.logical(moved.focus())
        })
        .unwrap_or_else(|| {
            let caret = self.caret();
            let byte = if start {
                self.draft[..caret]
                    .char_indices()
                    .rfind(|(_, ch)| LINE_BREAKS.contains(ch))
                    .map_or(0, |(i, ch)| i + ch.len_utf8())
            } else {
                self.draft[caret..]
                    .find(LINE_BREAKS)
                    .map_or(self.draft.len(), |i| caret + i)
            };
            Caret {
                byte,
                ..Default::default()
            }
        })
    }

    fn move_vertically(
        &self,
        g: &EditGeometry,
        selection: Selection,
        key: &KeyCode,
        extend: bool,
    ) -> (Cursor, f32) {
        use KeyCode::{Arrow, PageUp};
        let layout = &g.layout;
        let caret = selection.focus().geometry(layout, 0.0);
        let scale = layout.scale();
        let x = self.preferred_x.unwrap_or(caret.x0 as f32 / scale);
        let y = caret.y0.midpoint(caret.y1) as f32;
        let up = matches!(key, Arrow(NavDirection::Up) | PageUp);
        let direction = if up { -1 } else { 1 };
        let target_y = if matches!(key, Arrow(_)) {
            let probe = selection.move_lines(layout, direction, extend).focus();
            let target = probe.geometry(layout, 0.0);
            if target.y0 == caret.y0 {
                return (probe, x);
            }
            target.y0.midpoint(target.y1) as f32
        } else {
            let line_height = (caret.y1 - caret.y0) as f32;
            let page = (g.size[1] * scale - line_height).max(line_height);
            y + direction as f32 * page
        };
        (Cursor::from_point(layout, x * scale, target_y), x)
    }
}

fn replace_text(draft: &mut SmolStr, range: Range<usize>, text: &str) -> bool {
    if draft[range.clone()] == *text {
        return false;
    }
    *draft = format_smolstr!("{}{text}{}", &draft[..range.start], &draft[range.end..]);
    true
}

fn grapheme_floor(text: &str, index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    text.grapheme_indices(true)
        .rfind(|(i, _)| *i <= index)
        .map_or(0, |(i, _)| i)
}
fn step_text(text: &str, caret: usize, backwards: bool, word: bool) -> usize {
    let mut words = text.unicode_word_indices();
    let mut clusters = text.grapheme_indices(true);
    let next = match (word, backwards) {
        (true, true) => words.rfind(|(i, _)| *i < caret).map(|(i, _)| i),
        (true, false) => words.map(|(i, word)| i + word.len()).find(|&i| i > caret),
        (false, true) => clusters.rfind(|(i, _)| *i < caret).map(|(i, _)| i),
        (false, false) => clusters.find(|(i, _)| *i > caret).map(|(i, _)| i),
    };
    next.unwrap_or(if backwards { 0 } else { text.len() })
}

pub(super) const LINE_BREAKS: [char; 7] = [
    '\n', '\r', '\u{2028}', '\u{2029}', '\u{85}', '\u{b}', '\u{c}',
];

pub(super) fn single_line_text<'a>(edit: &TextEditState, text: &'a str) -> Cow<'a, str> {
    if edit.config().is_some_and(|config| config.multiline) || !text.contains(LINE_BREAKS) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .filter(|ch| !LINE_BREAKS.contains(ch))
            .collect(),
    )
}
