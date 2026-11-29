use std::ops::Range;

use fret_render::{Color, DrawList, Rect};
use parley::{Affinity, BoundingBox, Cursor, Selection};
use smol_str::SmolStr;
use unicode_segmentation::UnicodeSegmentation;

use super::{
    TextEditState, TextLayout, Utf16Range, cache::CachedTextLayout, first_line_caret,
    ime::byte_range, logical_rect, paint_mark, positive_or,
};
use crate::{
    DirtyFlags, NodeId, NodeKind, UiTree,
    behaviors::Interaction,
    input::{ChangeSource, CommitPolicy, EditPhase, KeyCode, KeyStroke, NavDirection},
    layout::Length,
    semantics::SemanticsFlags,
    tree::accessors,
    value::{UiValue, update},
};

impl TextEditState {
    accessors! {
        pub(crate) fn sync(&mut self, text: SmolStr) -> () = {
            self.selection = [text.len(); 2];
            self.draft = text;
            *self.geometry.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        };
        pub fn draft(&self) -> &str = self.draft.as_str();
        pub fn is_editing(&self) -> bool = self.original.is_some();
        pub fn caret(&self) -> usize = self.selection[1];
        pub fn caret_utf16(&self) -> usize = self.utf16_offset(self.caret());
        pub fn selection(&self) -> Range<usize> = self.selection[0].min(self.caret())..self.selection[0].max(self.caret());
        pub(crate) fn composing(&self) -> bool = self.composition.is_some();
        pub(super) fn marked_range(&self) -> Option<Range<usize>> = Some(self.composition.as_ref()?.marked.clone());
        pub(super) fn utf16_byte_range(&self, range: Utf16Range) -> Option<Range<usize>> = byte_range(&self.draft, range);
        pub(super) fn utf16_offset(&self, byte: usize) -> usize = self.draft[..byte].encode_utf16().count();
        pub(super) fn to_utf16(&self, range: Range<usize>) -> Utf16Range = Utf16Range::new(self.utf16_offset(range.start), self.utf16_offset(range.end));
        fn geometry<T>(&self, f: impl FnOnce(&TextLayout, Rect, f32) -> T) -> Option<T> = {
            let geometry = self.geometry.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let (layout, bounds, font_size) = geometry.as_ref()?;
            Some(f(layout, *bounds, *font_size))
        };
        pub(super) fn range_bounds(&self, range: Range<usize>) -> Option<Rect> = self.geometry(|layout, bounds, font_size| {
            let selection = selection_at(layout, [range.start, range.end]);
            let mut rect = None;
            selection.geometry_with(layout, |r, _| {
                rect = Some(rect.map_or(r, |prev: BoundingBox| prev.union(r)));
            });
            rect.map_or_else(|| caret_rect(layout, bounds, selection, font_size), |r| logical_rect(layout, bounds, r))
        });
    }
    pub(super) fn replace(&mut self, range: Range<usize>, text: &str) {
        let end = range.start + text.len();
        let mut draft = self.draft.to_string();
        draft.replace_range(range, text);
        self.sync(draft.into());
        self.selection = [end; 2];
    }
    pub(super) fn clear_mark(&mut self) -> bool {
        let Some(mark) = self.composition.take() else {
            return false;
        };
        self.replace(mark.marked, &mark.replaced);
        self.selection = mark.selection;
        true
    }
    pub(super) fn set_geometry(&self, text: &CachedTextLayout, bounds: Rect) -> f32 {
        let Length::Px(font_size) = text.style.font_size else {
            unreachable!("cached font size is resolved")
        };
        *self
            .geometry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((text.layout.clone(), bounds, font_size));
        font_size
    }
    pub(super) fn paint(
        &self,
        text: &CachedTextLayout,
        bounds: Rect,
        color: Color,
        show_selection: bool,
        out: &mut DrawList,
    ) {
        let font_size = self.set_geometry(text, bounds);
        if !show_selection || color.a <= 0.0 {
            return;
        }
        let layout = &text.layout;
        let rect = |box_| logical_rect(layout, bounds, box_);
        let selection = selection_at(layout, self.selection);
        selection.geometry_with(layout, |r, _| {
            paint_mark(out, rect(r), color.modulate_alpha(0.25))
        });
        if let Some(mark) = &self.composition {
            selection_at(layout, [mark.marked.start, mark.marked.end]).geometry_with(
                layout,
                |r, _| {
                    let mut r = rect(r);
                    r.y += r.height - 1.0;
                    r.height = 1.0;
                    paint_mark(out, r, color);
                },
            );
        }
        if selection.is_collapsed() {
            paint_mark(out, caret_rect(layout, bounds, selection, font_size), color);
        }
    }
}

impl UiTree {
    accessors! {
        /// Enables editing on focus for a plain-text node.
        pub fn set_text_input(&mut self, id: NodeId, enabled: bool) -> () = {
            if self.is_text_input(id) == enabled { return; }
            if enabled {
                let Some(edit) = self.text_state_mut(id) else { return; };
                edit.enabled = true;
                if self.focused() == Some(id) { self.focus_text(self.interaction_root(id), id); }
            } else {
                self.set_text_editing(id, false);
                self.text_edits.remove(id);
            }
            self.mark_semantics(id);
        };
        fn text_state_mut(&mut self, id: NodeId) -> Option<&mut TextEditState> = {
            let NodeKind::Text(text) = self.kinds.get(id)? else { return None; };
            Some(self.text_edits.entry(id)?.or_insert_with(|| TextEditState {
                draft: text.clone(), selection: [text.len(); 2], ..Default::default()
            }))
        };
        #[must_use]
        pub fn cancel_text_editing(&mut self, id: NodeId) -> bool = self.finish_text(id, None, ChangeSource::Programmatic);
        pub(crate) fn cancel_text_edits_in(&mut self, root: NodeId) -> () = {
            if self.text_edits.is_empty() { return; }
            let mut pending: smallvec::SmallVec<[_; 16]> = smallvec::smallvec![root];
            while let Some(id) = pending.pop() {
                let _ = self.cancel_text_editing(id);
                pending.extend(self.inline_children(id));
            }
        };
        pub(crate) fn is_text_input(&self, id: NodeId) -> bool = self.text_edit(id).is_some_and(|edit| edit.enabled);
        pub(crate) fn focus_text(&mut self, root: NodeId, id: NodeId) -> bool = self.is_text_input(id) && self.begin_text(root, id);
    }
    pub fn set_text_editing(&mut self, id: NodeId, editing: bool) {
        if !editing {
            let source = self.active_input_device().source();
            self.finish_text(id, Some(CommitPolicy::Blur), source);
        } else {
            self.begin_text(self.interaction_root(id), id);
        }
    }
    pub(crate) fn finish_text(
        &mut self,
        id: NodeId,
        commit: Option<CommitPolicy>,
        source: ChangeSource,
    ) -> bool {
        let binding = self.write_binding(id, "value");
        let discard = commit.is_none()
            || commit == Some(CommitPolicy::Blur)
                && binding.is_some_and(|b| b.commit == CommitPolicy::Enter);
        let Some(edit) = self.text_edits.get_mut(id) else {
            return false;
        };
        let Some(original) = edit.original.take() else {
            return false;
        };
        edit.clear_mark();
        let changed = edit.draft != original;
        if discard {
            edit.sync(original);
        }
        let (enabled, published) = (edit.enabled, std::mem::take(&mut edit.published));
        self.sync_text_draft(id);
        if let Some(binding) = binding.filter(|b| published || changed && commit == Some(b.commit))
        {
            let phase = if discard {
                EditPhase::Cancel
            } else {
                EditPhase::Commit
            };
            let draft = self.text_edits[id].draft.clone();
            self.text_action(id, binding, phase, source, draft);
        }
        if !enabled {
            self.text_edits.remove(id);
        }
        self.finished_editing.insert(id);
        self.reset_key_chord();
        true
    }
    accessors! {
        pub(super) fn begin_text(&mut self, root: NodeId, id: NodeId) -> bool = {
            if !self.can_interact_in(root, id, Interaction::Edit) { return false; }
            let Some(edit) = self.text_state_mut(id) else { return false; };
            if !edit.is_editing() {
                edit.original = Some(edit.draft.clone());
                self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::A11Y);
            }
            true
        };
        fn text_action(&mut self, id: NodeId, binding: crate::WriteBinding, phase: EditPhase, source: ChangeSource, text: SmolStr) -> () =
            self.emit_action(binding.action(id, UiValue::Str(text.into()), phase, source));
        fn publish_text_draft(&mut self, id: NodeId, binding: crate::WriteBinding, source: ChangeSource) -> () = {
            use CommitPolicy::{Change, Session};
            let edit = &mut self.text_edits[id];
            let draft = edit.draft.clone();
            match binding.commit {
                Change => { edit.original = Some(draft.clone()); self.text_action(id, binding, EditPhase::Commit, source, draft); }
                Session => {
                    if !std::mem::replace(&mut edit.published, true) && let Some(base) = edit.original.clone() {
                        self.text_action(id, binding, EditPhase::Begin, source, base);
                    }
                    self.text_action(id, binding, EditPhase::Live, source, draft);
                }
                _ => {}
            }
        };
    }
    pub(super) fn sync_text_draft(&mut self, id: NodeId) {
        let text = self.text_edits[id].draft.clone();
        let changed = update(&mut self.kinds[id], NodeKind::Text(text));
        let mut dirty = DirtyFlags::PAINT | DirtyFlags::A11Y;
        dirty.set(DirtyFlags::LAYOUT, changed);
        self.mark_dirty(id, dirty);
    }
    accessors! {
        pub(super) fn active_text_edit(&self, id: NodeId) -> Option<&TextEditState> = self.text_edit(id).filter(|edit| edit.is_editing());
        pub(crate) fn selection_edit(&self, id: NodeId) -> Option<&TextEditState> = self.text_edit(id).filter(|edit|
            edit.is_editing() || edit.enabled && self.semantic_flags(id).contains(SemanticsFlags::READ_ONLY));
        pub(super) fn secret_text(&self, id: NodeId) -> bool = self.semantic_flags(id).contains(SemanticsFlags::SECRET);
        pub(super) fn replace_draft(&mut self, root: NodeId, id: NodeId, range: Range<usize>, text: &str, source: ChangeSource) -> bool = {
            if !self.can_interact_in(root, id, Interaction::Edit) { return false; }
            let edit = &mut self.text_edits[id];
            let base = edit.composition.take();
            let previous = base.as_ref().map_or(&edit.draft[range.clone()], |mark| &mark.replaced);
            let changed = previous != text;
            edit.replace(range, text);
            self.sync_text_draft(id);
            if changed {
                if let Some(binding) = self.write_binding(id, "value") {
                    self.publish_text_draft(id, binding, source);
                }
                let _ = self.emit_cue(id, crate::CueTrigger::ValueChange, source, crate::SeatId::PRIMARY, self.center(id));
            }
            true
        };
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
            let text = text.to_owned();
            self.replace_draft(root, id, range, "", source).then_some(text)
        };
        /// Replaces the focused selection, including in password editors, outside preedit.
        #[must_use]
        pub fn paste_text(&mut self, root: NodeId, text: &str, source: ChangeSource) -> bool = {
            let Some(id) = self.focused() else { return false; };
            let Some(range) = self.active_text_edit(id).filter(|edit| !edit.composing()).map(TextEditState::selection) else { return false; };
            self.replace_draft(root, id, range, text, source)
        };
        pub(super) fn set_text_selection(&mut self, id: NodeId, selection: [usize; 2]) -> () = {
            if update(&mut self.text_edits[id].selection, selection) {
                self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::A11Y);
            }
        };
    }

    pub(super) fn text_byte_at(
        &self,
        id: NodeId,
        edit: &TextEditState,
        point: [f32; 2],
    ) -> Option<usize> {
        let [x, y] = self.node_inverse(id)?.point(point);
        edit.geometry(|layout, bounds, _| {
            let scale = layout.scale();
            let cursor = Cursor::from_point(layout, (x - bounds.x) * scale, (y - bounds.y) * scale);
            grapheme_floor(&edit.draft, cursor.index())
        })
    }
    pub(crate) fn select_text_at(
        &mut self,
        root: NodeId,
        id: NodeId,
        point: [f32; 2],
        extend: bool,
    ) -> bool {
        if self.focused() != Some(id) || !self.can_interact_in(root, id, Interaction::Read) {
            return false;
        }
        let Some(edit) = self.selection_edit(id).filter(|edit| !edit.composing()) else {
            return false;
        };
        let caret = self.text_byte_at(id, edit, point).unwrap_or(edit.caret());
        self.set_text_selection(id, [if extend { edit.selection[0] } else { caret }, caret]);
        true
    }
    pub(crate) fn edit_text_key(&mut self, root: NodeId, id: NodeId, stroke: &KeyStroke) -> bool {
        use KeyCode::{Arrow, Backspace, Delete, End, Enter, Home};
        use NavDirection::{Left, Right, Up};
        let Some(edit) = self.selection_edit(id) else {
            return false;
        };
        let text = edit.draft();
        let caret = edit.caret();
        let mods = stroke.modifiers;
        let word = if cfg!(target_os = "macos") {
            mods.alt && !mods.meta && !mods.ctrl
        } else {
            mods.ctrl && !mods.alt && !mods.meta
        };
        let source = ChangeSource::Keyboard;
        let next = match &stroke.key {
            _ if stroke.primary_letter(b'a') => {
                self.set_text_selection(id, [0, text.len()]);
                return true;
            }
            Enter if edit.is_editing() => {
                return self
                    .write_binding(id, "value")
                    .is_some_and(|b| b.commit == CommitPolicy::Blur)
                    || self.finish_text(id, Some(CommitPolicy::Enter), source);
            }
            Backspace | Delete if edit.is_editing() => {
                let mut range = edit.selection();
                if range.is_empty() {
                    let other = step_text(text, caret, stroke.key == Backspace, word);
                    range = other.min(caret)..other.max(caret);
                }
                return self.replace_draft(root, id, range, "", source);
            }
            Arrow(dir @ (Left | Right)) if !cfg!(target_os = "macos") || !mods.primary() => {
                let reversed = *dir == Left;
                let range = edit.selection();
                if !word && !mods.shift && !range.is_empty() {
                    if reversed { range.start } else { range.end }
                } else {
                    step_text(text, caret, reversed, word)
                }
            }
            Home | End | Arrow(_) => edit
                .geometry(|layout, _, _| {
                    let selection = selection_at(layout, edit.selection);
                    match stroke.key {
                        Home | Arrow(Left) => selection.line_start(layout, mods.shift),
                        End | Arrow(Right) => selection.line_end(layout, mods.shift),
                        Arrow(Up) => selection.previous_line(layout, mods.shift),
                        _ => selection.next_line(layout, mods.shift),
                    }
                    .focus()
                    .index()
                })
                .unwrap_or_else(|| match stroke.key {
                    Home | Arrow(Left) => text[..caret].rfind('\n').map_or(0, |i| i + 1),
                    End | Arrow(Right) => {
                        text[caret..].find('\n').map_or(text.len(), |i| caret + i)
                    }
                    _ => caret,
                }),
            _ => return false,
        };
        let next = grapheme_floor(text, next);
        let anchor = if mods.shift { edit.selection[0] } else { next };
        self.set_text_selection(id, [anchor, next]);
        true
    }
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
accessors! {
    fn caret_rect(layout: &TextLayout, bounds: Rect, selection: Selection, font_size: f32) -> Rect = {
        let caret = selection.focus().geometry(layout, layout.scale());
        let rect = logical_rect(layout, bounds, caret);
        if rect.width > 0.0 { Rect { height: positive_or(rect.height, font_size), ..rect } }
        else { first_line_caret(bounds, font_size) }
    };
    fn selection_at(layout: &TextLayout, [anchor, focus]: [usize; 2]) -> Selection = {
        let cursor = |index| Cursor::from_byte_index(layout, index, Affinity::Downstream);
        Selection::new(cursor(anchor), cursor(focus))
    };
}
