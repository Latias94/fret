use std::ops::Range;

use fret_render::{Color, DrawList, Rect};
use parley::{Affinity, BaseDirection, BoundingBox, Cursor, Selection};
use smol_str::SmolStr;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use super::{
    DocRevision, RevisionRange, TextDirection, TextDocument, TextEditConfig, TextEditState,
    TextStyle, Utf16Range,
    bidi::paragraph_direction_at,
    buffer::EditBuffer,
    geometry::{Caret, EditGeometry, EditViewport},
    history::{Edit, EditKind, EditSelection, HistoryDirection},
    ime::{ImeCommitState, byte_range},
    paint_mark,
    session::{EditorOwner, EditorSession},
};
use crate::{
    DirtyFlags, EventKind, NodeId, NodeKind, OccupantEpoch, SeatId, UiTree,
    behaviors::Interaction,
    input::{
        ChangeReason, ChangeSource, CommitPolicy, EditMode, EditPhase, KeyCode, KeyStroke,
        Modifiers, NavDirection, ShortcutPlatform,
    },
    semantics::SemanticsFlags,
    tree::{accessors, next_identity},
    value::UiValue,
};

impl TextDocument {
    fn apply(&mut self, changed: bool, selection: EditSelection) {
        self.revision = DocRevision(next_identity());
        if changed {
            assert!(
                self.content_revision < u64::MAX,
                "content revision exhausted"
            );
            self.content_revision += 1;
        }
        self.selection = selection;
    }
}

impl Default for TextEditState {
    fn default() -> Self {
        Self::new(OccupantEpoch::INITIAL, SmolStr::default(), false)
    }
}

impl TextEditState {
    fn new(occupant_epoch: OccupantEpoch, text: SmolStr, share_source: bool) -> Self {
        let identity = next_identity();
        let draft = if share_source {
            EditBuffer::shared(text)
        } else {
            EditBuffer::from(text.as_str())
        };
        Self {
            document: TextDocument {
                selection: EditSelection::at(draft.len()),
                draft,
                revision: DocRevision(identity),
                content_revision: 0,
                composition: None,
                history: Default::default(),
                share_source,
            },
            occupant_epoch,
            editor_incarnation: identity,
            config: None,
            session: None,
            caret_elapsed: 0.0,
            pending_change_echoes: std::collections::VecDeque::new(),
            selectable: false,
            selection_gesture: None,
            preferred_x: None,
            published: false,
            viewport: EditViewport::default(),
            ime_commit: ImeCommitState::Idle,
            ime_epoch: identity,
            text_run_epoch: identity,
            secret_baseline: None,
        }
    }

    pub(crate) fn sync_external_authoritative(&mut self, text: SmolStr) {
        let changed = if self.document.share_source && self.config.is_none() && !self.is_editing() {
            let changed = self.draft() != text.as_str();
            self.document.draft = EditBuffer::shared(text);
            changed
        } else {
            let len = self.draft().len();
            self.document.draft.replace(0..len, text.as_str())
        };
        self.sync_authoritative(changed);
    }

    fn sync_authoritative(&mut self, changed: bool) {
        let ime_state = match self.ime_commit {
            ImeCommitState::Retired => Some(ImeCommitState::Retired),
            ImeCommitState::Idle if !self.composing() => None,
            _ => Some(ImeCommitState::Superseded),
        };
        self.reset_document(changed);
        if let Some(state) = ime_state {
            self.advance_ime_epoch(state);
        }
    }

    fn reset_document(&mut self, changed: bool) {
        let text = &self.document.draft;
        if let Some(session) = &mut self.session {
            session.baseline.clone_from(text);
        }
        let selection = if self.is_editing() {
            let mut selection = self
                .document
                .composition
                .take()
                .map_or(self.selection_state(), |mark| mark.selection);
            selection.bytes = selection.bytes.map(|byte| grapheme_floor(text, byte));
            selection
        } else {
            self.document.composition = None;
            EditSelection::at(text.len())
        };
        self.document.history.clear();
        self.pending_change_echoes.clear();
        self.apply_document(changed, selection);
        if !changed {
            self.invalidate_geometry();
        }
    }

    fn reinitialize(&mut self, occupant_epoch: OccupantEpoch) {
        let changed = self.session.take().is_some_and(|session| {
            let changed = self.document.draft != session.baseline;
            self.document.draft = session.baseline;
            changed
        });
        self.reset_document(changed);
        self.advance_ime_epoch(ImeCommitState::Retired);
        self.occupant_epoch = occupant_epoch;
        self.editor_incarnation = self.doc_revision().0;
        self.secret_baseline = None;
        self.published = false;
        self.viewport = EditViewport::default();
        self.caret_elapsed = 0.0;
    }

    fn record_change_echo(&mut self, draft: EditBuffer) {
        const MAX_PENDING_ECHOES: usize = 64;
        if self.pending_change_echoes.len() >= MAX_PENDING_ECHOES {
            self.pending_change_echoes.pop_front();
        }
        self.pending_change_echoes.push_back(draft);
    }

    pub(crate) fn protect_shared_text(&mut self) {
        self.document.share_source = false;
        self.document.draft.protect();
        if let Some(session) = &mut self.session {
            session.baseline.protect();
        }
    }

    pub(crate) fn consume_controlled_text_echo(&mut self, text: &str) -> bool {
        if !self.is_editing() {
            return false;
        }
        if let Some(pos) = self
            .pending_change_echoes
            .iter()
            .position(|entry| entry.as_str() == text)
        {
            self.pending_change_echoes.drain(..=pos);
            return true;
        }
        self.session
            .as_ref()
            .is_some_and(|session| session.baseline.as_str() == text)
    }

    accessors! {
        pub(crate) fn invalidate_geometry(&mut self) -> () = {
            self.text_run_epoch = next_identity();
            self.viewport.geometry = None;
            self.viewport.last_reveal = None;
        };
        pub(super) fn reset_reveal(&mut self) -> () = { self.viewport.last_reveal = None; };
        /// Increases when the draft's bytes change.
        pub fn content_revision(&self) -> u64 = self.document.content_revision;
        /// Identifies the current document transaction, including selection and composition changes.
        pub fn doc_revision(&self) -> DocRevision = self.document.revision;
        /// Identifies the current editor within the retained node slot.
        pub fn editor_incarnation(&self) -> u64 = self.editor_incarnation;
        /// Provenance for the draft and installed text-run mapping.
        pub fn text_run_epoch(&self) -> u64 = self.text_run_epoch;
        pub(crate) fn belongs_to(&self, occupant_epoch: OccupantEpoch) -> bool = self.occupant_epoch == occupant_epoch;
        /// Records the current content for later equality checks without exporting it.
        pub fn mark_secret_baseline(&mut self) -> () = { self.secret_baseline = Some(self.document.draft.clone()); };
        /// Returns whether the current content equals the recorded baseline.
        pub fn matches_secret_baseline(&self) -> bool = self.secret_baseline.as_ref().is_some_and(|baseline| *baseline == self.document.draft);
        /// Borrows the current unmasked draft, including active preedit text.
        pub fn draft(&self) -> &str = self.document.draft.as_str();
        /// Returns the editor configuration, or `None` for selection-only state.
        pub fn config(&self) -> Option<TextEditConfig> = self.config;
        /// Reports whether a draft edit session is open.
        pub fn is_editing(&self) -> bool = self.session.is_some();
        pub(crate) fn is_draft_unmodified(&self) -> bool = self.session.as_ref().is_some_and(|session| session.baseline == self.document.draft);
        /// Returns the selection's focus endpoint as a UTF-8 byte offset.
        pub fn caret(&self) -> usize = self.document.selection.bytes[1];
        /// Returns the selection's focus endpoint as a UTF-16 code-unit offset.
        pub fn caret_utf16(&self) -> usize = self.utf16_offset(self.caret());
        /// Returns the selected UTF-8 byte range with endpoints in ascending order.
        pub fn selection(&self) -> Range<usize> = self.document.selection.range();
        pub(crate) fn composing(&self) -> bool = self.document.composition.is_some();
        pub(super) fn utf16_byte_range(&self, range: Utf16Range) -> Option<Range<usize>> = byte_range(self.draft(), range);
        pub(super) fn utf16_offset(&self, byte: usize) -> usize = self.draft()[..byte].encode_utf16().count();
        pub(super) fn to_utf16(&self, range: Range<usize>) -> Utf16Range = Utf16Range::new(self.utf16_offset(range.start), self.utf16_offset(range.end));
        pub(super) fn geometry<T>(&self, f: impl FnOnce(&EditGeometry, [f32; 2]) -> T) -> Option<T> = {
            Some(f(self.viewport.geometry.as_ref()?, self.viewport.edit_scroll))
        };
        pub(super) fn selection_in(&self, geometry: &EditGeometry) -> Selection = {
            let selection = self.selection_state();
            geometry.selection(selection.bytes, selection.affinity)
        };
        pub(super) fn selection_state(&self) -> EditSelection = self.document.selection;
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
        caret.byte = grapheme_floor(self.draft(), caret.byte);
        caret
    }

    pub(super) fn stamp_range(&self, range: Range<usize>) -> RevisionRange {
        RevisionRange {
            editor_incarnation: self.editor_incarnation(),
            doc_revision: self.doc_revision(),
            start: range.start,
            end: range.end,
        }
    }

    pub(super) fn validate_range(&self, range: RevisionRange) -> Option<Range<usize>> {
        if range.editor_incarnation != self.editor_incarnation()
            || range.doc_revision != self.doc_revision()
        {
            return None;
        }
        let bytes = range.start..range.end;
        self.draft().get(bytes.clone())?;
        Some(bytes)
    }

    pub(super) fn apply_document(&mut self, changed: bool, selection: EditSelection) {
        self.document.apply(changed, selection);
        self.selection_gesture = None;
        self.preferred_x = None;
        if changed {
            self.invalidate_geometry();
        }
    }

    fn replace_recorded(&mut self, range: Range<usize>, text: &str, kind: EditKind) -> bool {
        let removed = &self.document.draft[range.clone()];
        let before = self.document.selection;
        let start = range.start;
        let edit = (removed != text).then(|| Edit::new(start, removed, text));
        let changed = self.document.draft.replace(range, text);
        let after = replacement_caret(self.draft(), start, text);
        if let Some(edit) = edit {
            self.document.share_source = false;
            self.document
                .history
                .record(edit, [before, after], kind, &self.document.draft);
        } else {
            self.document.history.stop_coalescing();
        }
        self.apply_document(changed, after);
        changed
    }

    pub(super) fn limit_replacement<'a>(&self, range: &Range<usize>, text: &'a str) -> &'a str {
        let Some(maximum) = self.config.and_then(|config| config.max_length) else {
            return text;
        };
        let retained = self.draft()[..range.start]
            .chars()
            .chain(self.draft()[range.end..].chars())
            .take(maximum)
            .count();
        let end = text
            .char_indices()
            .nth(maximum - retained)
            .map_or(text.len(), |(byte, _)| byte);
        &text[..end]
    }

    fn replay_history(&mut self, direction: HistoryDirection) -> Option<bool> {
        let (draft, selection) = self
            .document
            .history
            .step(direction, &self.document.draft)?;
        let changed = self.draft() != draft.as_str();
        if changed {
            self.document.draft = draft;
        }
        self.apply_document(changed, selection);
        self.retire_pending_ime();
        Some(changed)
    }
    pub(super) fn project_scroll(&self, geometry: &EditGeometry, reveal: bool) -> [f32; 2] {
        self.project_scroll_in(geometry, reveal, geometry.size)
    }

    fn project_scroll_in(&self, geometry: &EditGeometry, reveal: bool, size: [f32; 2]) -> [f32; 2] {
        if reveal {
            geometry.reveal(
                self.selection_in(geometry).focus(),
                self.viewport.edit_scroll,
                size,
            )
        } else {
            [0.0; 2]
        }
    }

    pub(super) fn caret_to_reveal(&mut self, origin: [f32; 2]) -> Option<Rect> {
        let geometry = self.viewport.geometry.as_ref()?;
        let caret = geometry
            .caret_rect(self.selection_in(geometry).focus())
            .translated(origin);
        let selected = self.selection_state();
        let stamp = (caret, selected.bytes, selected.affinity);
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
            && let Some(mark) = self.marked_range()
        {
            geometry
                .selection([mark.start, mark.end], [Affinity::Downstream; 2])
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
        let Some(edit) = self.text_edit_mut(id) else {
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
            self.refresh_text_occupant(id);
            if self.text_edit(id).and_then(TextEditState::config) == config { return; }
            if config.is_some() && !matches!(self.kind(id), Some(NodeKind::Text(_))) { return; }
            if self.is_text_input(id) { let _ = self.cancel_text_editing(id); }
            if config.is_some() || self.is_text_selectable(id) {
                let reconfigure = self.text_edit(id).is_some();
                let Some(edit) = self.text_state_mut(id) else { return; };
                if reconfigure {
                    edit.reinitialize(edit.occupant_epoch);
                    self.sync_text_draft(id);
                }
                let edit = &mut self.text_edits[id];
                edit.config = config;
            } else {
                self.text_edits.remove(id);
            }
            self.refresh_text_pseudo(id);
            let focused = self.focused_seats().find(|&(_, target)| target == id);
            if config.is_some() && let Some((seat, _)) = focused {
                let surface = self.focus_surface(seat).unwrap_or_else(|| self.interaction_root(id));
                self.focus_text_for_seat(surface, seat, id);
            }
            self.mark_dirty(id, DirtyFlags::LAYOUT | DirtyFlags::PAINT | DirtyFlags::A11Y);
        };
        pub(super) fn text_state_mut(&mut self, id: NodeId) -> Option<&mut TextEditState> = {
            self.refresh_text_occupant(id);
            self.materialize_cached_text_for_editor(id);
            let epoch = self.occupant_epoch(id)?;
            let share_source = !self.secret_text(id);
            let text = match self.kinds.get(id)? {
                NodeKind::Text(text) => text,
                NodeKind::RichText(rich) => &rich.text,
                _ => return None,
            };
            Some(self.text_edits.entry(id)?.or_insert_with(|| TextEditState::new(epoch, text.clone(), share_source)))
        };
        pub(crate) fn current_text_edit(&self, id: NodeId) -> Option<&TextEditState> = {
            let edit = self.text_edit(id)?;
            edit.belongs_to(self.occupant_epoch(id)?).then_some(edit)
        };
        pub(super) fn text_edit_mut(&mut self, id: NodeId) -> Option<&mut TextEditState> = {
            let epoch = self.occupant_epoch(id)?;
            self.text_edits.get_mut(id).filter(|edit| edit.belongs_to(epoch))
        };
        pub(crate) fn refresh_text_occupant(&mut self, id: NodeId) -> () = {
            if let Some(edit) = self.text_edit(id)
                && self.occupant_epoch(id).is_some_and(|epoch| !edit.belongs_to(epoch))
            {
                self.retire_text_occupant(id);
            }
        };
        /// Closes an active draft, restores its baseline, and queues cancellation for a published edit.
        /// Returns whether an edit session was closed.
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
        pub(crate) fn focus_text(&mut self, root: NodeId, id: NodeId) -> bool = self.focus_text_for_seat(root, SeatId::PRIMARY, id);
        pub(crate) fn focus_text_for_seat(&mut self, root: NodeId, seat: SeatId, id: NodeId) -> bool = {
            let editing = self.is_text_input(id) && self.begin_text_for_seat(root, seat, id);
            if editing { self.resume_text_ime_for_seat(root, seat, id); }
            editing
        };
    }

    /// Retires the editor credentials and draft session after the node's occupant epoch advances.
    pub(crate) fn retire_text_occupant(&mut self, node: NodeId) {
        let Some(epoch) = self.occupant_epoch(node) else {
            return;
        };
        let Some(edit) = self.text_edits.get_mut(node) else {
            return;
        };
        let editing = edit.is_editing();
        edit.reinitialize(epoch);
        self.sync_text_draft(node);
        if editing {
            self.finished_editing.insert(node);
        }
    }

    /// Opens a draft through the editor's interaction surface or ends it with blur settlement.
    pub fn set_text_editing(&mut self, id: NodeId, editing: bool) {
        if !editing {
            let seat = self
                .current_text_edit(id)
                .and_then(TextEditState::owner)
                .map_or(SeatId::PRIMARY, |owner| owner.seat.seat);
            let source = self.active_input_device_for_seat(seat).source();
            self.finish_text(id, Some(CommitPolicy::Blur), source, ChangeReason::Blur);
        } else {
            let seat = self.event_seat();
            let root = self
                .focus_surface(seat)
                .filter(|_| self.focused_for_seat(seat) == Some(id))
                .unwrap_or_else(|| self.interaction_root(id));
            self.begin_text_for_seat(root, seat, id);
        }
    }
    pub(crate) fn blur_text_for_seat(&mut self, id: NodeId, seat: SeatId, source: ChangeSource) {
        if let Some(owner) = self.current_text_edit(id).and_then(TextEditState::owner) {
            if owner.seat.seat != seat {
                return;
            }
        } else if self
            .focused_seats()
            .any(|(other, target)| other != seat && target == id)
        {
            return;
        }
        self.blur_text(id, source);
    }

    pub(crate) fn blur_text(&mut self, id: NodeId, source: ChangeSource) {
        self.finish_text(id, Some(CommitPolicy::Blur), source, ChangeReason::Blur);
        let secret = self.secret_text(id);
        if let Some(edit) = self.text_edit_mut(id) {
            edit.reset_reveal();
            if secret {
                edit.document.history.clear();
            }
        }
        self.deselect_blurred_text(id);
    }

    fn deselect_blurred_text(&mut self, id: NodeId) {
        let Some(edit) = self.text_edit_mut(id) else {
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
            self.set_text_selection(id, [0, edit.draft().len()]);
        }
    }

    pub(crate) fn finish_text(
        &mut self,
        id: NodeId,
        commit: Option<CommitPolicy>,
        source: ChangeSource,
        reason: ChangeReason,
    ) -> bool {
        self.finish_text_with_commit(id, commit, source, reason, false)
    }

    fn finish_text_with_commit(
        &mut self,
        id: NodeId,
        commit: Option<CommitPolicy>,
        source: ChangeSource,
        reason: ChangeReason,
        force_commit: bool,
    ) -> bool {
        let Some(owner) = self.current_text_edit(id).and_then(TextEditState::owner) else {
            if commit.is_none()
                && let Some(edit) = self.text_edit_mut(id)
            {
                edit.document.history.clear();
            }
            return false;
        };
        let surface = owner.surface.node;
        let seat = owner.seat.seat;
        self.with_input_origin(surface, seat, |tree| {
            let finished = tree.finish_owned_text(id, commit, source, reason, force_commit);
            if finished {
                tree.cancel_key_chords_on_seat(surface, seat);
            }
            finished
        })
    }

    fn finish_owned_text(
        &mut self,
        id: NodeId,
        commit: Option<CommitPolicy>,
        source: ChangeSource,
        reason: ChangeReason,
        force_commit: bool,
    ) -> bool {
        let binding = self.write_binding(id, "value");
        let discard = commit.is_none()
            || commit == Some(CommitPolicy::Blur)
                && binding.is_some_and(|b| b.commit == CommitPolicy::Enter);
        let Some(edit) = self.text_edit_mut(id) else {
            return false;
        };
        if !discard && edit.composing() {
            let Some(changed) = edit.commit_mark(None) else {
                return false;
            };
            self.publish_text_change(id, changed, source, ChangeReason::ImeCommit);
        }
        let edit = &mut self.text_edits[id];
        let Some(session) = edit.session.take() else {
            return false;
        };
        edit.selection_gesture = None;
        let changed = edit.draft() != session.baseline.as_str();
        if discard {
            edit.document.draft = session.baseline;
            edit.sync_authoritative(changed);
        } else {
            edit.apply_document(false, edit.selection_state());
            edit.retire_pending_ime();
        }
        edit.document.history.finish_groups();
        if discard
            || binding.is_none_or(|b| b.commit != CommitPolicy::Change)
            || commit == Some(CommitPolicy::Blur)
        {
            edit.pending_change_echoes.clear();
        }
        edit.reset_reveal();
        let enabled = edit.config.is_some() || edit.selectable;
        let published = std::mem::take(&mut edit.published);
        self.sync_text_draft(id);
        if !self.secret_text(id)
            && let Some(binding) = binding
                .filter(|b| published || (changed || force_commit) && commit == Some(b.commit))
        {
            let phase = if discard {
                EditPhase::Cancel
            } else {
                EditPhase::Commit
            };
            let draft = self.text_edits[id].draft().into();
            self.text_action(id, binding, phase, source, reason, draft);
        }
        if !enabled {
            self.text_edits.remove(id);
        }
        self.finished_editing.insert(id);
        true
    }

    /// Sets the complete value of a public text editor through its normal commit path.
    /// Setting an unchanged idle editor is a no-op. An active draft still commits.
    #[must_use]
    pub fn set_semantic_text_value(&mut self, root: NodeId, id: NodeId, value: &str) -> bool {
        if !self.semantic_action_allowed(root, id, crate::semantics::SemanticsActions::EDIT_TEXT) {
            return false;
        }
        let Some(edit) = self.current_text_edit(id).filter(|edit| !edit.composing()) else {
            return false;
        };
        let draft = edit.draft();
        if value != draft {
            let normalized = single_line_text(edit, value);
            if edit.limit_replacement(&(0..draft.len()), normalized.as_deref().unwrap_or(value))
                != draft
            {
                let range = Utf16Range::new(0, draft.encode_utf16().count());
                return self.edit_semantic_text_utf16(root, id, range, value);
            }
        }
        if !edit.is_editing() {
            return true;
        }
        if !self.owns_text_session(root, SeatId::PRIMARY, id) {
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
        let committed = self.finish_text_with_commit(
            id,
            Some(commit),
            ChangeSource::Programmatic,
            reason,
            true,
        );
        if committed && self.focused() == Some(id) {
            self.focus_text(root, id);
        }
        committed
    }

    pub(crate) fn cancel_text_draft(
        &mut self,
        root: NodeId,
        id: NodeId,
        source: ChangeSource,
    ) -> bool {
        if source == ChangeSource::Keyboard
            && self
                .active_text_edit(id)
                .and_then(TextEditState::config)
                .is_some_and(|config| config.clear_on_escape)
            && self.clear_text(root, id, source)
        {
            return true;
        }
        let secret = self.secret_text(id);
        let pending = self
            .active_text_edit(id)
            .is_some_and(|edit| secret || edit.published || !edit.is_draft_unmodified());
        pending && self.finish_text(id, None, source, ChangeReason::Escape)
    }

    pub(crate) fn clear_linked_text(&mut self, control: NodeId, source: ChangeSource) -> bool {
        let Some(id) = self
            .text_clear_target(control)
            .filter(|&id| self.is_text_input(id))
        else {
            return false;
        };
        let seat = self.event_seat();
        let root = self.interaction_root(control);
        if !self.can_interact_for_seat(root, seat, control, Interaction::Activate)
            || !self.can_interact_for_seat(root, seat, id, Interaction::Edit)
        {
            return false;
        }
        if self
            .active_text_edit(id)
            .is_some_and(TextEditState::composing)
        {
            return true;
        }
        if self.focused_for_seat(seat) != Some(id) && !self.set_focus_for_seat(root, seat, id) {
            return false;
        }
        self.owns_text_session(root, seat, id) && {
            self.clear_text(root, id, source);
            true
        }
    }

    fn clear_text(&mut self, root: NodeId, id: NodeId, source: ChangeSource) -> bool {
        let secret = self.secret_text(id);
        let Some(edit) = self
            .active_text_edit(id)
            .filter(|edit| !edit.composing() && (secret || !edit.draft().is_empty()))
        else {
            return false;
        };
        self.replace_draft(
            root,
            id,
            0..edit.draft().len(),
            "",
            source,
            (EditKind::Isolated, ChangeReason::Typing),
        )
    }

    accessors! {
        pub(crate) fn begin_text(&mut self, root: NodeId, id: NodeId) -> bool = self.begin_text_for_seat(root, SeatId::PRIMARY, id);
        pub(crate) fn begin_text_for_seat(&mut self, root: NodeId, seat: SeatId, id: NodeId) -> bool = {
            if !matches!(self.kind(id), Some(NodeKind::Text(_))) || !self.can_interact_for_seat(root, seat, id, Interaction::Edit) { return false; }
            if let Some(owner) = self.current_text_edit(id).and_then(TextEditState::owner) {
                if self.owns_text_session(root, seat, id) { return true; }
                if seat != SeatId::PRIMARY || owner.seat.seat == seat { return false; }
                self.with_input_origin(owner.surface.node, owner.seat.seat, |tree| {
                    tree.blur_editor_ime(owner.surface.node, id);
                });
                let Some(surface) = self.occupant_id(root) else { return false; };
                let owner = EditorOwner { surface, seat: self.seat_stamp(seat) };
                if let Some(session) = self.text_edit_mut(id).and_then(|edit| edit.session.as_mut()) {
                    session.owner = owner;
                    return true;
                }
            }
            let Some(surface) = self.occupant_id(root) else { return false; };
            let owner = EditorOwner { surface, seat: self.seat_stamp(seat) };
            let Some(edit) = self.text_state_mut(id) else { return false; };
            if edit.selectable && edit.config.is_none() { return false; }
            edit.session = Some(EditorSession { owner, baseline: edit.document.draft.clone() });
            edit.reset_reveal();
            edit.caret_elapsed = 0.0;
            self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::A11Y);
            true
        };
        fn text_action(&mut self, id: NodeId, binding: crate::WriteBinding, phase: EditPhase, source: ChangeSource, reason: ChangeReason, text: SmolStr) -> () =
            self.emit_path_edit_with_reason(id, binding.path, EditMode::Absolute(UiValue::Str(text.into())), phase, source, reason);
    }
    fn publish_text_change(
        &mut self,
        id: NodeId,
        changed: bool,
        source: ChangeSource,
        reason: ChangeReason,
    ) {
        use CommitPolicy::{Change, Session};
        let secret = self.secret_text(id);
        if changed && let Some(binding) = self.write_binding(id, "value") {
            let edit = &mut self.text_edits[id];
            match binding.commit {
                Change => {
                    let draft = edit.document.draft.clone();
                    if let Some(session) = &mut edit.session {
                        session.baseline = draft.clone();
                    }
                    edit.record_change_echo(draft.clone());
                    if !secret {
                        self.text_action(
                            id,
                            binding,
                            EditPhase::Commit,
                            source,
                            reason,
                            draft.as_str().into(),
                        );
                    }
                }
                Session if !secret => {
                    let draft = edit.draft().into();
                    if !std::mem::replace(&mut edit.published, true)
                        && let Some(base) = edit
                            .session
                            .as_ref()
                            .map(|session| session.baseline.as_str().into())
                    {
                        self.text_action(id, binding, EditPhase::Begin, source, reason, base);
                    }
                    self.text_action(id, binding, EditPhase::Live, source, reason, draft);
                }
                _ => {}
            }
        }
        if changed && !secret {
            let event = EventKind::named("change");
            if let Some(handler) = self.authored_handler(id, &event) {
                let draft = std::sync::Arc::from(self.text_edits[id].draft());
                let seat = self.event_seat();
                let (surface, tx) = self.trigger_origin(id);
                let _ = self.queue_scoped_authored_event(
                    id,
                    id,
                    &event,
                    handler,
                    crate::input::AuthoredEventInput {
                        source_kind: source,
                        seat,
                        surface,
                        tx,
                        point: None,
                        command_context: None,
                        payload: Some(UiValue::Str(draft)),
                    },
                );
            }
        }
        if changed || secret {
            let _ = self.emit_cue(
                id,
                crate::CueTrigger::ValueChange,
                source,
                self.event_seat(),
                self.center(id),
            );
        }
    }
    /// Publishes the same invalidation for each accepted mutation of a masked draft.
    pub(crate) fn sync_text_draft(&mut self, id: NodeId) {
        self.sync_text_draft_from(id, None);
    }

    pub(crate) fn sync_text_draft_from(&mut self, id: NodeId, source: Option<&SmolStr>) {
        let draft = self.text_edits[id].draft();
        let changed = match self.kinds.get_mut(id) {
            Some(NodeKind::Text(text)) if text.as_str() != draft => {
                *text = source
                    .filter(|source| source.as_str() == draft)
                    .map_or_else(|| draft.into(), SmolStr::clone);
                true
            }
            _ => false,
        };
        let mut dirty = DirtyFlags::PAINT | DirtyFlags::A11Y;
        dirty.set(DirtyFlags::LAYOUT, changed || self.secret_text(id));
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
        (kind, reason): (EditKind, ChangeReason),
    ) -> bool {
        let seat = self.event_seat();
        if !self.owns_text_session(root, seat, id)
            || !self.can_interact_for_seat(root, seat, id, Interaction::Edit)
        {
            return false;
        }
        let Some(edit) = self.text_edit_mut(id).filter(|edit| edit.is_editing()) else {
            return false;
        };
        if edit.draft().get(range.clone()).is_none() {
            return false;
        }
        let normalized = single_line_text(edit, text);
        let text = edit.limit_replacement(&range, normalized.as_deref().unwrap_or(text));
        let changed = if edit.composing() {
            if reason != ChangeReason::ImeCommit || edit.marked_range().as_ref() != Some(&range) {
                return false;
            }
            let Some(changed) = edit.commit_mark(Some(text)) else {
                return false;
            };
            changed
        } else {
            if reason == ChangeReason::ImeCommit
                && edit.pending_ime_range().as_ref() != Some(&range)
            {
                return false;
            }
            edit.replace_recorded(range, text, kind)
        };
        if reason == ChangeReason::ImeCommit {
            edit.ime_commit = ImeCommitState::Idle;
        } else {
            edit.retire_pending_ime();
        }
        self.sync_text_draft(id);
        self.publish_text_change(id, changed, source, reason);
        true
    }

    accessors! {
        /// Reports whether the editor has active marked text or a pending IME-owned commit range.
        pub fn text_commit_is_ime(&self, id: NodeId) -> bool = self.active_text_edit(id)
            .is_some_and(|edit| edit.marked_range().is_some() || edit.pending_ime_range().is_some());
        pub(super) fn active_text_edit(&self, id: NodeId) -> Option<&TextEditState> = self.current_text_edit(id).filter(|edit| edit.is_editing());
        pub(crate) fn selection_edit(&self, id: NodeId) -> Option<&TextEditState> = self.current_text_edit(id).filter(|edit|
            edit.is_editing() || edit.selectable || edit.config.is_some() && self.has_presentation_flag(id, SemanticsFlags::READ_ONLY));
        pub(super) fn secret_text(&self, id: NodeId) -> bool = self.text_presentation(id).is_masked();
        fn clipboard_selection(&self, root: NodeId, seat: SeatId) -> Option<(NodeId, Range<usize>, &str)> = {
            let id = self.focused_for_seat(seat)?;
            if self.visible_text_seat(root, id) != Some(seat) { return None; }
            let edit = self.selection_edit(id).filter(|edit| !edit.composing())?;
            let range = edit.selection();
            if range.is_empty() || self.secret_text(id) { return None; }
            Some((id, range.clone(), edit.draft().get(range)?))
        };
        /// Borrows selected text without exporting secrets or active preedit.
        pub fn copy_selection(&self, root: NodeId) -> Option<&str> = self.copy_selection_for_seat(root, SeatId::PRIMARY);
        pub(crate) fn copy_selection_for_seat(&self, root: NodeId, seat: SeatId) -> Option<&str> =
            self.clipboard_selection(root, seat).map(|(_, _, text)| text);
        /// Cuts the selection through the binding commit path when copying is allowed.
        pub fn cut_selection(&mut self, root: NodeId, source: ChangeSource) -> Option<String> = {
            self.with_input_origin(root, SeatId::PRIMARY, |tree| tree.cut_focused_selection(root, source))
        };
        pub(crate) fn cut_focused_selection(&mut self, root: NodeId, source: ChangeSource) -> Option<String> = {
            let (id, range, text) = self.clipboard_selection(root, self.event_seat())?;
            self.active_text_edit(id)?;
            let text = text.to_owned();
            self.replace_draft(root, id, range, "", source, (EditKind::Isolated, ChangeReason::Typing)).then_some(text)
        };
        /// Replaces the focused selection, including in password editors, outside preedit.
        #[must_use]
        pub fn paste_text(&mut self, root: NodeId, text: &str, source: ChangeSource) -> bool = {
            self.with_input_origin(root, SeatId::PRIMARY, |tree| tree.paste_focused_text(root, text, source))
        };
        pub(crate) fn paste_focused_text(&mut self, root: NodeId, text: &str, source: ChangeSource) -> bool = {
            let Some(id) = self.focused_for_seat(self.event_seat()) else { return false; };
            let Some(edit) = self.active_text_edit(id).filter(|edit| !edit.composing()) else { return false; };
            let range = edit.selection();
            self.replace_draft(root, id, range, text, source, (EditKind::Isolated, ChangeReason::Typing))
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
        let [x, y] = self.content_to_surface(id)?.unproject(point)?;
        Some([(x - origin[0]) * scale, (y - origin[1]) * scale])
    }

    pub(super) fn installed_text_point(
        &self,
        id: NodeId,
        point: [f32; 2],
        edit: &TextEditState,
        geometry: &EditGeometry,
        scroll: [f32; 2],
    ) -> Option<[f32; 2]> {
        let sample = self.text_projection(id);
        let scroll = sample.map_or(scroll, |sample| {
            let visible = self.content_in_box(id, sample.outer);
            let focused = self
                .text_selection_surface(id)
                .is_some_and(|root| self.is_text_selection_visible(root, id));
            edit.project_scroll_in(geometry, focused, [visible.width, visible.height])
        });
        let align = self.text_vertical_align(id);
        let origin =
            self.presented_text_origin(id, sample, self.content_bounds(id)?, |bounds, snap| {
                align.origin(bounds, scroll, snap, geometry.block, !geometry.single_line)
            });
        self.parley_point(id, point, origin, geometry.layout.scale())
    }

    pub(super) fn text_caret_at(
        &self,
        id: NodeId,
        edit: &TextEditState,
        point: [f32; 2],
    ) -> Option<Caret> {
        edit.geometry(|geometry, scroll| {
            let point = self.installed_text_point(id, point, edit, geometry, scroll)?;
            Some(edit.caret_at(geometry, point))
        })?
    }
    pub(super) fn set_visual_selection(
        &mut self,
        id: NodeId,
        selection: [Caret; 2],
        preferred_x: Option<f32>,
    ) -> bool {
        let Some(edit) = self.text_edit_mut(id) else {
            return false;
        };
        let marked = edit.marked_range();
        if edit.composing() && marked.is_none() {
            return false;
        }
        let selection = EditSelection {
            bytes: selection.map(|p| p.byte),
            affinity: selection.map(|p| p.affinity),
        };
        if !selection
            .bytes
            .into_iter()
            .all(|byte| is_grapheme_boundary(edit.draft(), byte))
        {
            return false;
        }
        edit.document.history.stop_coalescing();
        edit.apply_document(false, selection);
        if let Some(marked) = marked {
            let owned = edit.stamp_ime_range(marked);
            if let Some(mark) = &mut edit.document.composition {
                mark.owned = owned;
            }
        }
        edit.retire_pending_ime();
        edit.preferred_x = preferred_x;
        self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::A11Y);
        self.reset_caret_blink(id);
        true
    }

    /// Groups subsequent edits in this active session into one undo step.
    /// Nested groups close at the matching outermost `end_undo_group`.
    /// A successful undo or redo, an authoritative write, or session settlement closes the group.
    #[must_use]
    pub fn begin_undo_group(&mut self, id: NodeId) -> bool {
        self.text_edit_mut(id)
            .filter(|edit| edit.is_editing())
            .is_some_and(|edit| edit.document.history.begin_group())
    }

    /// Closes one level of the editor's undo group. Returns false if no group is open.
    #[must_use]
    pub fn end_undo_group(&mut self, id: NodeId) -> bool {
        self.text_edit_mut(id)
            .is_some_and(|edit| edit.document.history.end_group())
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
        let seat = self.event_seat();
        if !self.owns_text_session(root, seat, id)
            || !self.can_interact_for_seat(root, seat, id, Interaction::Edit)
        {
            return false;
        }
        let Some(edit) = self
            .text_edit_mut(id)
            .filter(|edit| edit.is_editing() && !edit.composing())
        else {
            return false;
        };
        let changed = edit.replay_history(direction);
        if changed.is_some() || self.secret_text(id) {
            self.sync_text_draft(id);
        }
        self.publish_text_change(
            id,
            changed.unwrap_or(false),
            ChangeSource::Keyboard,
            ChangeReason::Typing,
        );
        true
    }

    pub(crate) fn edit_text_key(&mut self, root: NodeId, id: NodeId, stroke: &KeyStroke) -> bool {
        use KeyCode::{Backspace, Delete, Enter, NumpadEnter};
        let platform = self.shortcut_platform();
        if let Some(edit) = self.text_edit_mut(id)
            && !edit.composing()
            && !stroke.modifiers.ctrl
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
            edit.resume_ime();
        }
        let Some(edit) = self.selection_edit(id) else {
            return false;
        };
        if stroke.primary_letter_for(platform, b'a') {
            self.set_text_selection(id, [0, edit.draft().len()]);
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
                            (EditKind::Isolated, ChangeReason::Typing),
                        );
                }
                if mods.shortcut() && !primary {
                    return false;
                }
                let policy = self
                    .write_binding(id, "value")
                    .map(|binding| binding.commit);
                let blur_bound = policy == Some(CommitPolicy::Blur);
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
                    && let Some(edit) = self.text_edit_mut(id)
                {
                    edit.document.history.clear();
                }
                let submit = (mods.without_locks() == Modifiers::default() || explicit_submit)
                    && self.trigger(id, &EventKind::Submit, source);
                if handled
                    && matches!(policy, Some(CommitPolicy::Change | CommitPolicy::Blur))
                    && self.focused_for_seat(self.event_seat()) == Some(id)
                {
                    let _ = self.begin_text_for_seat(root, self.event_seat(), id);
                }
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
                return self.replace_draft(
                    root,
                    id,
                    range,
                    "",
                    source,
                    (kind, ChangeReason::Typing),
                );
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
        self.set_visual_selection(id, [anchor, next], preferred_x)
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
        let selection = self.selection_state();
        std::array::from_fn(|i| Caret {
            byte: selection.bytes[i],
            affinity: selection.affinity[i],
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
                        byte: self.draft().len(),
                        affinity: Affinity::Upstream,
                    },
                    None,
                ));
            }
            Arrow(Up) if command => return Some((Caret::default(), None)),
            Arrow(Down) if command => {
                return Some((
                    Caret {
                        byte: self.draft().len(),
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
                    || !is_grapheme_boundary(self.draft(), g.logical(cursor).byte)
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
                    let rtl = paragraph_direction_at(self.draft(), caret, direction)
                        == BaseDirection::Rtl;
                    let reversed = (dir == Left) != rtl;
                    let range = self.selection();
                    if !mods.shift && !range.is_empty() && !word {
                        if reversed { range.start } else { range.end }
                    } else {
                        step_text(self.draft(), caret, reversed, word)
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
                self.draft()[..caret]
                    .char_indices()
                    .rfind(|(_, ch)| LINE_BREAKS.contains(ch))
                    .map_or(0, |(i, ch)| i + ch.len_utf8())
            } else {
                self.draft()[caret..]
                    .find(LINE_BREAKS)
                    .map_or(self.draft().len(), |i| caret + i)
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

pub(super) fn replacement_caret(draft: &str, start: usize, text: &str) -> EditSelection {
    EditSelection::at(grapheme_ceil(draft, start + text.len()))
}

pub(super) fn is_grapheme_boundary(text: &str, index: usize) -> bool {
    text.is_char_boundary(index)
        && GraphemeCursor::new(index, text.len(), true).is_boundary(text, 0) == Ok(true)
}

pub(super) fn grapheme_floor(text: &str, index: usize) -> usize {
    let index = text.floor_char_boundary(index);
    let mut cursor = GraphemeCursor::new(index, text.len(), true);
    if cursor.is_boundary(text, 0) == Ok(true) {
        index
    } else {
        cursor.prev_boundary(text, 0).ok().flatten().unwrap_or(0)
    }
}

pub(super) fn grapheme_ceil(text: &str, index: usize) -> usize {
    let index = text.ceil_char_boundary(index);
    let mut cursor = GraphemeCursor::new(index, text.len(), true);
    if cursor.is_boundary(text, 0) == Ok(true) {
        index
    } else {
        cursor
            .next_boundary(text, 0)
            .ok()
            .flatten()
            .unwrap_or(text.len())
    }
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

pub(super) fn single_line_text(edit: &TextEditState, text: &str) -> Option<EditBuffer> {
    if edit.config().is_some_and(|config| config.multiline) || !text.contains(LINE_BREAKS) {
        return None;
    }
    let mut normalized = EditBuffer::default();
    for part in text.split(LINE_BREAKS) {
        normalized.append(part);
    }
    Some(normalized)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{FocusMode, InputEvent, NodeStyle, PathId, UiAction, WriteBinding};

    pub(in crate::text) fn editor(value: &str) -> (UiTree, NodeId) {
        let mut tree = UiTree::new();
        let id = tree.spawn(
            NodeKind::Text(value.into()),
            NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
        );
        tree.set_text_input(id, Some(TextEditConfig::default()));
        assert!(tree.set_focus_in(id, id));
        (tree, id)
    }

    #[test]
    fn selectable_labels_share_long_text_until_edit_or_secret_presentation() {
        use crate::semantics::SemanticsNode;

        let text = SmolStr::new("One retained allocation serves both selectable labels.");
        let mut tree = UiTree::new();
        let spawn = |tree: &mut UiTree| {
            tree.spawn(
                NodeKind::Text(text.clone()),
                NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
            )
        };
        let first = spawn(&mut tree);
        let second = spawn(&mut tree);
        for id in [first, second] {
            tree.set_text_selectable(id, true);
            assert_eq!(tree.text_edit(id).unwrap().draft().as_ptr(), text.as_ptr());
        }

        tree.node_mut(first)
            .unwrap()
            .set_semantics(Some(SemanticsNode::default().with(|node| {
                node.flags = SemanticsFlags::SECRET;
            })))
            .unwrap();
        assert_eq!(tree.text_edit(first).unwrap().draft(), text.as_str());
        assert_ne!(
            tree.text_edit(first).unwrap().draft().as_ptr(),
            text.as_ptr()
        );

        tree.set_text_input(second, Some(TextEditConfig::default()));
        assert!(tree.set_focus_in(second, second));
        assert!(tree.insert_text(second, second, "!", ChangeSource::Keyboard));
        let edit = tree.text_edit(second).unwrap();
        assert_ne!(edit.draft().as_ptr(), text.as_ptr());
        assert!(edit.draft().ends_with('!'));
        assert_eq!(
            edit.session.as_ref().unwrap().baseline.as_str(),
            text.as_str()
        );
    }

    pub(in crate::text) fn bind(tree: &mut UiTree, id: NodeId, commit: CommitPolicy) {
        tree.set_write_bindings(
            id,
            &[(
                "value".into(),
                WriteBinding {
                    path: PathId(7),
                    commit,
                },
            )],
        );
    }

    #[test]
    fn matching_binding_echo_preserves_undo_but_identical_authority_resets_it() {
        let (mut tree, id) = editor("abc");
        bind(&mut tree, id, CommitPolicy::Change);
        let undo = KeyStroke::logical(
            KeyCode::Character("z".into()),
            tree.shortcut_platform().primary_modifiers(),
        );
        assert!(tree.paste_text(id, "!", ChangeSource::Keyboard));
        let revision = tree.text_edit(id).unwrap().doc_revision();
        assert!(!tree.apply_property(id, "value", &UiValue::from("abc!")));
        assert_eq!(tree.text_edit(id).unwrap().doc_revision(), revision);
        assert!(tree.edit_history_key(id, id, &undo));
        assert_eq!(tree.text_edit(id).unwrap().draft(), "abc");

        assert!(tree.paste_text(id, "!", ChangeSource::Keyboard));
        tree.node_mut(id).unwrap().set_text("abc!").unwrap();
        assert!(tree.edit_history_key(id, id, &undo));
        assert_eq!(tree.text_edit(id).unwrap().draft(), "abc!");
    }

    #[test]
    fn failed_undo_preserves_the_document_and_action_queue() {
        let (mut tree, id) = editor("é");
        bind(&mut tree, id, CommitPolicy::Session);
        assert!(tree.paste_text(id, "😀", ChangeSource::Keyboard));
        let undo = KeyStroke::logical(
            KeyCode::Character("z".into()),
            tree.shortcut_platform().primary_modifiers(),
        );
        let edit = &mut tree.text_edits[id];
        edit.document.draft = "é😃".into();
        let revision = edit.doc_revision();
        let content = edit.content_revision();
        let selection = edit.visual_selection();
        let actions = tree.pending_actions().len();
        assert!(tree.edit_history_key(id, id, &undo));
        let edit = tree.text_edit(id).unwrap();
        assert_eq!(edit.draft(), "é😃");
        assert_eq!(edit.doc_revision(), revision);
        assert_eq!(edit.content_revision(), content);
        assert_eq!(edit.visual_selection(), selection);
        assert_eq!(tree.pending_actions().len(), actions);

        tree.text_edits[id].document.draft = "é😀".into();
        assert!(tree.edit_history_key(id, id, &undo));
        assert_eq!(tree.text_edit(id).unwrap().draft(), "é");
        assert_eq!(tree.pending_actions().len(), actions + 1);
    }

    #[derive(Clone)]
    struct Snapshot {
        text: String,
        selection: [Caret; 2],
    }

    impl Snapshot {
        fn new(text: &str) -> Self {
            Self {
                text: text.to_owned(),
                selection: [Caret {
                    byte: text.len(),
                    affinity: Affinity::Downstream,
                }; 2],
            }
        }

        fn span(&self) -> Range<usize> {
            let [a, b] = self.selection.map(|caret| caret.byte);
            a.min(b)..a.max(b)
        }

        fn splice(&mut self, span: Range<usize>, text: &str) -> Range<usize> {
            let inserted = span.start..span.start + text.len();
            self.text.replace_range(span, text);
            let caret = self
                .text
                .grapheme_indices(true)
                .map(|(byte, _)| byte)
                .find(|&byte| byte >= inserted.end)
                .unwrap_or(self.text.len());
            self.selection = [Caret {
                byte: caret,
                affinity: Affinity::Downstream,
            }; 2];
            inserted
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Operation<'a> {
        Select(usize, usize),
        Paste(&'a str),
        Preedit(&'a str),
        CommitIme(&'a str),
        CancelIme,
        Undo,
        Redo,
        Replace(&'a str),
        AdoptPreedit,
        Retire,
        Begin,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum RefIme {
        Idle,
        Superseded,
        Retired,
    }

    struct ReferenceEditor {
        draft: Snapshot,
        marked: Option<(Snapshot, Range<usize>)>,
        ime: RefIme,
        undo: Vec<(Snapshot, Snapshot)>,
        redo: Vec<(Snapshot, Snapshot)>,
        baseline: String,
        editing: bool,
        published: Option<String>,
        actions: Vec<(EditPhase, String)>,
    }

    impl ReferenceEditor {
        fn new(text: &str) -> Self {
            Self {
                draft: Snapshot::new(text),
                marked: None,
                ime: RefIme::Idle,
                undo: Vec::new(),
                redo: Vec::new(),
                baseline: text.to_owned(),
                editing: true,
                published: None,
                actions: Vec::new(),
            }
        }

        fn publish(&mut self) {
            if self.published.is_none() {
                self.actions.push((EditPhase::Begin, self.baseline.clone()));
                self.published = Some(self.baseline.clone());
            }
            self.actions
                .push((EditPhase::Live, self.draft.text.clone()));
        }

        fn record(&mut self, before: Snapshot) {
            if before.text != self.draft.text {
                self.undo.push((before, self.draft.clone()));
                self.redo.clear();
                self.publish();
            }
        }

        fn authoritative(&mut self, text: &str) {
            let had_mark = self.marked.is_some();
            let previous = self
                .marked
                .take()
                .map_or(self.draft.selection, |(before, _)| before.selection);
            if had_mark && self.ime != RefIme::Retired {
                self.ime = RefIme::Superseded;
            }
            self.baseline = text.to_owned();
            self.draft = Snapshot::new(text);
            if self.editing {
                self.draft.selection = previous.map(|caret| Caret {
                    byte: text
                        .grapheme_indices(true)
                        .map(|(byte, _)| byte)
                        .chain([text.len()])
                        .take_while(|&byte| byte <= caret.byte)
                        .last()
                        .unwrap(),
                    affinity: caret.affinity,
                });
            }
            self.undo.clear();
            self.redo.clear();
        }

        // Acceptance and whether the operation created a document revision.
        fn step(&mut self, op: Operation<'_>) -> (bool, bool) {
            match op {
                Operation::Select(a, b) => {
                    let text = &self.draft.text;
                    let endpoint = |units, affinity| {
                        text.grapheme_indices(true)
                            .map(|(byte, _)| byte)
                            .chain([text.len()])
                            .find(|&byte| text[..byte].encode_utf16().count() == units)
                            .map(|byte| Caret { byte, affinity })
                    };
                    let (Some(anchor), Some(focus)) = (
                        endpoint(a, Affinity::Upstream),
                        endpoint(b, Affinity::Downstream),
                    ) else {
                        return (false, false);
                    };
                    self.draft.selection = [anchor, focus];
                }
                Operation::Paste(text) => {
                    let before = self.draft.clone();
                    self.draft.splice(before.span(), text);
                    self.record(before);
                }
                Operation::Preedit(text) => {
                    if self.ime == RefIme::Retired {
                        return (false, false);
                    }
                    let (before, span) = self
                        .marked
                        .take()
                        .unwrap_or_else(|| (self.draft.clone(), self.draft.span()));
                    self.marked = Some((before, self.draft.splice(span, text)));
                    self.ime = RefIme::Idle;
                }
                Operation::CommitIme(text) => {
                    if let Some((before, span)) = self.marked.take() {
                        self.draft.splice(span, text);
                        self.record(before);
                        self.ime = RefIme::Idle;
                    } else if self.editing && self.ime == RefIme::Idle {
                        let before = self.draft.clone();
                        self.draft.splice(before.span(), text);
                        self.record(before);
                    } else {
                        return (false, false);
                    }
                }
                Operation::CancelIme => {
                    let Some((before, _)) = self.marked.take() else {
                        return (false, false);
                    };
                    self.draft = before;
                    self.ime = RefIme::Idle;
                }
                Operation::Undo => {
                    let Some((before, after)) = self.undo.pop() else {
                        return (true, false);
                    };
                    self.draft = before.clone();
                    self.redo.push((before, after));
                    self.publish();
                }
                Operation::Redo => {
                    let Some((before, after)) = self.redo.pop() else {
                        return (true, false);
                    };
                    self.draft = after.clone();
                    self.undo.push((before, after));
                    self.publish();
                }
                Operation::Replace(text) => self.authoritative(text),
                Operation::AdoptPreedit => self.authoritative(&self.draft.text.clone()),
                Operation::Retire => {
                    self.editing = false;
                    if let Some(begin_baseline) = self.published.take() {
                        self.actions.push((EditPhase::Cancel, begin_baseline));
                    }
                    self.ime = RefIme::Retired;
                    self.authoritative(&self.baseline.clone());
                }
                Operation::Begin => {
                    self.editing = true;
                    return (true, false);
                }
            }
            (true, true)
        }
    }

    #[test]
    fn editor_matches_snapshot_reference_across_scripts() {
        use Operation::*;
        for suffix in ["asciiz", "שלום", "العربية", "👩‍🚀"] {
            let a = format!("A😀e\u{301}{suffix}");
            let end = a.encode_utf16().count();
            let (mut tree, id) = editor(&a);
            bind(&mut tree, id, CommitPolicy::Session);
            let mut model = ReferenceEditor::new(&a);
            let primary = tree.shortcut_platform().primary_modifiers();
            let mut retired_revision = None;
            for op in [
                Select(2, 3),
                Select(4, 5),
                Select(end, 5),
                Paste("אב"),
                Paste("é"),
                Undo,
                Undo,
                Redo,
                Paste("👩‍🚀"),
                Redo,
                Preedit("ni"),
                Preedit("你"),
                Preedit("你"),
                CommitIme("你"),
                Undo,
                Redo,
                Preedit("試"),
                CancelIme,
                CommitIme("typed"),
                Undo,
                Preedit("文"),
                AdoptPreedit,
                CancelIme,
                CommitIme("late"),
                Undo,
                Preedit("新"),
                CommitIme("新"),
                Undo,
                Replace("é"),
                Retire,
                Replace("B"),
                Begin,
                CommitIme("old A"),
                Retire,
                Replace(&a),
                Begin,
                CommitIme("old B"),
            ] {
                let edit = tree.text_edit(id).unwrap();
                let before = edit.draft().to_owned();
                let (revision, content, incarnation) = (
                    edit.doc_revision(),
                    edit.content_revision(),
                    edit.editor_incarnation(),
                );
                let (accepted, revised) = model.step(op);
                let observed = match op {
                    Select(a, b) => tree.validate_and_apply_text_selection(
                        id,
                        revision,
                        (a, Affinity::Upstream),
                        (b, Affinity::Downstream),
                    ),
                    Paste(text) => tree.paste_text(id, text, ChangeSource::Keyboard),
                    Preedit(text) => {
                        tree.dispatch(
                            id,
                            InputEvent::ImePreedit {
                                text: text.into(),
                                selection_utf16: None,
                            },
                            Default::default(),
                        )
                        .consumed
                    }
                    CommitIme(text) => {
                        tree.dispatch(id, InputEvent::TextCommit(text.into()), Default::default())
                            .consumed
                    }
                    CancelIme => tree.discard_text_preedit(id, id),
                    Undo | Redo => tree.edit_history_key(
                        id,
                        id,
                        &KeyStroke::logical(
                            KeyCode::Character("z".into()),
                            Modifiers {
                                shift: matches!(op, Redo),
                                ..primary
                            },
                        ),
                    ),
                    Replace(text) => tree.set_text_authoritative(id, text).is_ok(),
                    AdoptPreedit => tree.set_text_authoritative(id, before.as_str()).is_ok(),
                    Retire => {
                        retired_revision = Some(revision);
                        assert!(tree.retire_occupant(id).is_some());
                        assert!(
                            tree.current_text_edit(id)
                                .is_some_and(|edit| edit.editor_incarnation() > incarnation)
                        );
                        assert!(tree.text_edit(id).unwrap().config().is_some());
                        assert!(!tree.is_text_editing(id));
                        assert!(!tree.validate_and_apply_text_selection(
                            id,
                            revision,
                            (0, Affinity::Upstream),
                            (0, Affinity::Downstream),
                        ));
                        assert!(!tree.discard_text_preedit(id, id));
                        assert!(!tree.commit_text(id, id, "late", ChangeSource::Keyboard));
                        true
                    }
                    Begin => {
                        tree.set_text_editing(id, true);
                        tree.is_text_editing(id)
                    }
                };
                let edit = tree.text_edit(id).unwrap();
                assert_eq!(observed, accepted, "{suffix} {op:?}");
                assert_eq!(edit.draft(), model.draft.text, "{suffix} {op:?}");
                assert_eq!(
                    edit.visual_selection(),
                    model.draft.selection,
                    "{suffix} {op:?}"
                );
                assert_eq!(
                    edit.marked_range(),
                    model.marked.as_ref().map(|(_, span)| span.clone()),
                    "{suffix} {op:?}"
                );
                assert_eq!(edit.is_editing(), model.editing, "{suffix} {op:?}");
                assert_eq!(
                    edit.doc_revision().cmp(&revision),
                    if revised {
                        std::cmp::Ordering::Greater
                    } else {
                        std::cmp::Ordering::Equal
                    },
                    "{suffix} {op:?}"
                );
                assert_eq!(
                    edit.content_revision(),
                    content + u64::from(before != model.draft.text),
                    "{suffix} {op:?}"
                );
                assert_eq!(
                    edit.editor_incarnation() > incarnation,
                    matches!(op, Retire)
                );
                let actions = tree
                    .drain_actions()
                    .map(|action| match action {
                        UiAction::SetPath {
                            phase,
                            mode: EditMode::Absolute(value),
                            ..
                        } => (phase, value.as_str().unwrap().to_owned()),
                        other => panic!("unexpected action: {other:?}"),
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    actions,
                    std::mem::take(&mut model.actions),
                    "{suffix} {op:?}"
                );
                if let Some(stale) = retired_revision {
                    assert!(!tree.validate_and_apply_text_selection(
                        id,
                        stale,
                        (0, Affinity::Downstream),
                        (0, Affinity::Upstream)
                    ));
                }
            }
        }
    }
}
