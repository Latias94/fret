use std::ops::Range;

use fret_render::Rect;
use unicode_segmentation::UnicodeSegmentation;

use super::{
    Composition, RevisionRange, TextEditState, TextLayoutCache,
    edit::{
        LINE_BREAKS, grapheme_ceil, grapheme_floor, is_grapheme_boundary, replacement_caret,
        single_line_text,
    },
    history::{Edit, EditKind, EditSelection},
};
use crate::{
    NodeId, UiTree,
    behaviors::Interaction,
    input::{ChangeReason, ChangeSource, CommitPolicy, SeatId},
    tree::{accessors, records},
};

/// A half-open range of UTF-16 code units. Splitting a surrogate pair is invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utf16Range {
    /// Inclusive UTF-16 code-unit offset from the start of the document.
    pub start: usize,
    /// Exclusive UTF-16 code-unit offset from the start of the document.
    pub end: usize,
}

impl Utf16Range {
    /// Stores the endpoints. The consuming editor validates them against its current document.
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ImeRange {
    epoch: u64,
    range: RevisionRange,
}

/// The editor occupant, focus generation, IME epoch, and document range of an in-flight commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImeCommitStamp {
    input: super::TextInputStamp,
    range: ImeRange,
}

impl ImeCommitStamp {
    pub(crate) fn editor(self) -> NodeId {
        self.input.occupant.node
    }

    pub(crate) fn seat(self) -> SeatId {
        self.input.seat.seat
    }
}

#[derive(Clone, Copy)]
enum PreeditEnd {
    AwaitCommit,
    Cancel,
    Settled,
}

#[derive(Debug, Default)]
pub(super) enum ImeCommitState {
    #[default]
    Idle,
    Pending(ImeRange),
    /// A document or selection change interrupted the composition. A new preedit can start.
    Superseded,
    /// A replacement editor waits for focus, keyboard input, or native IME enable.
    Retired,
}

records! {
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    /// Host input method purpose for the focused editor.
    pub enum ImePurpose {
        /// General text input.
        #[default]
        Normal,
        /// Secret input, requesting password-aware platform behavior.
        Password,
        /// Integer or digit-oriented input.
        Number,
        /// Numeric input that requires a decimal separator.
        Decimal,
        /// Email address input.
        Email,
        /// Web address input.
        Url,
        /// Telephone number input.
        Phone,
        /// Search query input.
        Search,
    }
    #[derive(Clone, PartialEq)]
    /// Host IME state with a candidate area in surface-local logical pixels.
    pub struct ImeQuery {
        /// Focused editor that owns the IME session.
        pub node: NodeId,
        /// Input purpose to advertise to the platform.
        pub purpose: ImePurpose,
        /// Clipped caret or marked-text rectangle for candidate placement.
        pub cursor_area: Rect,
        /// Active marked text, in UTF-16 code units of the current draft.
        pub marked_range_utf16: Option<Utf16Range>,
    }
}

macro_rules! keyboard_hint {
    ($(#[$doc:meta])* $name:ident { $($(#[$variant_doc:meta])* $variant:ident => $spelling:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name { $($(#[$variant_doc])* $variant),+ }

        impl $name {
            /// Accepted spellings in authored input attributes.
            pub const AUTHORED_NAMES: &'static [&'static str] = &[$($spelling),+];

            /// Looks up an exact authored spelling.
            pub fn named(name: &str) -> Option<Self> {
                match name { $($spelling => Some(Self::$variant),)+ _ => None }
            }

            /// Returns the authored spelling used by host adapters.
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $spelling),+ }
            }
        }
    };
}

keyboard_hint! {
    /// Preferred software keyboard layout for a text editor.
    InputMode {
        /// Requests a general-purpose text keyboard.
        Text => "text",
        /// Requests a digit-oriented keyboard.
        Numeric => "numeric",
        /// Requests a numeric keyboard with a decimal separator.
        Decimal => "decimal",
        /// Requests a keyboard suited to search queries.
        Search => "search",
        /// Requests a keyboard suited to email addresses.
        Email => "email",
        /// Requests a keyboard suited to URLs.
        Url => "url",
        /// Requests that the platform leave the software keyboard closed.
        None => "none",
    }
}

keyboard_hint! {
    /// Preferred software keyboard action label for a text editor.
    EnterKeyHint {
        /// Labels the action key as Enter.
        Enter => "enter",
        /// Labels the action key as Done for completing input.
        Done => "done",
        /// Labels the action key as Go for navigation or submission.
        Go => "go",
        /// Labels the action key as Next for advancing to another field.
        Next => "next",
        /// Labels the action key as Search.
        Search => "search",
        /// Labels the action key as Send.
        Send => "send",
    }
}

impl TextEditState {
    pub(super) fn advance_ime_epoch(&mut self, state: ImeCommitState) {
        assert!(self.ime_epoch < u64::MAX, "IME epoch exhausted");
        self.ime_epoch += 1;
        self.ime_commit = state;
    }

    pub(super) fn retire_pending_ime(&mut self) {
        if matches!(self.ime_commit, ImeCommitState::Pending(_)) {
            self.advance_ime_epoch(ImeCommitState::Superseded);
        }
    }

    pub(crate) fn accepts_preedit(&self) -> bool {
        !matches!(self.ime_commit, ImeCommitState::Retired)
    }

    pub(crate) fn accepts_direct_commit(&self) -> bool {
        matches!(self.ime_commit, ImeCommitState::Idle)
    }

    pub(super) fn resume_ime(&mut self) {
        match self.ime_commit {
            ImeCommitState::Pending(_) => self.advance_ime_epoch(ImeCommitState::Idle),
            ImeCommitState::Superseded | ImeCommitState::Retired => {
                self.ime_commit = ImeCommitState::Idle
            }
            ImeCommitState::Idle => {}
        }
    }

    pub(super) fn stamp_ime_range(&self, range: Range<usize>) -> ImeRange {
        ImeRange {
            epoch: self.ime_epoch,
            range: self.stamp_range(range),
        }
    }

    fn validate_ime_range(&self, owned: ImeRange) -> Option<Range<usize>> {
        (owned.epoch == self.ime_epoch).then_some(())?;
        self.validate_range(owned.range)
    }

    pub(super) fn marked_range(&self) -> Option<Range<usize>> {
        self.validate_ime_range(self.document.composition.as_ref()?.owned)
    }

    pub(super) fn pending_ime_range(&self) -> Option<Range<usize>> {
        let ImeCommitState::Pending(owned) = self.ime_commit else {
            return None;
        };
        self.validate_ime_range(owned)
    }

    fn composition_commit_range(&self) -> Option<ImeRange> {
        if let Some(mark) = &self.document.composition {
            Some(mark.owned)
        } else if let ImeCommitState::Pending(owned) = self.ime_commit {
            Some(owned)
        } else {
            None
        }
    }

    fn update_mark(&mut self, span: Range<usize>, text: &str, selected: Option<Range<usize>>) {
        let marked = span.start..span.start + text.len();
        let mut composition = self.document.composition.take().unwrap_or_else(|| {
            self.document.history.stop_coalescing();
            Composition {
                owned: self.stamp_ime_range(span.clone()),
                replaced: self.draft()[span.clone()].into(),
                selection: self.selection_state(),
            }
        });
        let changed = self.document.draft.replace(span, text);
        let content = self.draft();
        let selection = selected.map_or_else(
            || replacement_caret(content, marked.start, text),
            |range| {
                let start = marked.start + range.start.min(text.len());
                let end = marked.start + range.end.min(text.len());
                let mut selection = EditSelection::at(grapheme_floor(content, start));
                if start != end {
                    selection.bytes[1] = grapheme_ceil(content, end);
                }
                selection
            },
        );
        self.apply_document(changed, selection);
        composition.owned = self.stamp_ime_range(marked);
        self.document.composition = Some(composition);
        self.ime_commit = ImeCommitState::Idle;
    }

    fn clear_mark(&mut self) -> bool {
        let Some(range) = self.marked_range() else {
            return false;
        };
        let Some(mark) = self.document.composition.take() else {
            return false;
        };
        let changed = self.document.draft.replace(range, &mark.replaced);
        self.apply_document(changed, mark.selection);
        self.document.history.stop_coalescing();
        true
    }

    pub(super) fn commit_mark(&mut self, text: Option<&str>) -> Option<bool> {
        let range = self.marked_range()?;
        let mark = self.document.composition.take()?;
        let start = range.start;
        let len = text.map_or(range.len(), str::len);
        let content_changed = text.is_some_and(|text| self.document.draft.replace(range, text));
        let text = &self.document.draft[start..start + len];
        let after = replacement_caret(&self.document.draft, start, text);
        let changed = if mark.replaced.as_str() != text {
            self.document.share_source = false;
            self.document.history.record(
                Edit::new(start, mark.replaced, text),
                [mark.selection, after],
                EditKind::Isolated,
                &self.document.draft,
            )
        } else {
            self.document.history.stop_coalescing();
            false
        };
        self.apply_document(content_changed, after);
        Some(changed)
    }
}

impl UiTree {
    /// Sets or clears the composition. The cursor range is UTF-16 relative to `text`.
    pub(crate) fn preedit_text(
        &mut self,
        root: NodeId,
        id: NodeId,
        candidate: &smol_str::SmolStr,
        selected: Option<Utf16Range>,
    ) -> bool {
        let text = candidate.as_str();
        if text.is_empty() {
            return self.clear_preedit(root, id, PreeditEnd::AwaitCommit);
        }
        let seat = self.event_seat();
        if !self.owns_text_session(root, seat, id)
            || !self.can_interact_for_seat(root, seat, id, Interaction::Edit)
        {
            return false;
        }
        let Some(edit) = self.text_edit_mut(id).filter(|edit| {
            edit.is_editing() && !matches!(edit.ime_commit, ImeCommitState::Retired)
        }) else {
            return false;
        };
        let normalized = single_line_text(edit, text);
        let sanitized = normalized.as_deref().unwrap_or(text);
        let selected = if let Some(range) = selected {
            let Some(range) = byte_range(text, range) else {
                return false;
            };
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
        } else {
            None
        };
        if sanitized.is_empty() {
            return self.clear_preedit(root, id, PreeditEnd::AwaitCommit);
        }
        let span = if edit.composing() {
            let Some(span) = edit.marked_range() else {
                return false;
            };
            span
        } else if matches!(edit.ime_commit, ImeCommitState::Pending(_)) {
            let Some(span) = edit.pending_ime_range() else {
                return false;
            };
            span
        } else {
            edit.selection()
        };
        let text = edit.limit_replacement(&span, sanitized);
        if text.is_empty() {
            self.clear_preedit(root, id, PreeditEnd::AwaitCommit);
            return true;
        }
        edit.update_mark(span, text, selected);
        self.sync_text_draft_from(id, Some(candidate));
        true
    }

    pub(crate) fn blur_editor_ime(&mut self, root: NodeId, id: NodeId) {
        let _ = self.cancel_preedit(root, id);
        let secret = self.secret_text(id);
        if let Some(edit) = self.text_edit_mut(id) {
            edit.reset_reveal();
            if secret {
                edit.document.history.clear();
            } else {
                edit.document.history.stop_coalescing();
            }
        }
    }

    pub(crate) fn cancel_preedit(&mut self, root: NodeId, id: NodeId) -> bool {
        self.clear_preedit(root, id, PreeditEnd::Cancel)
    }

    fn clear_preedit(&mut self, root: NodeId, id: NodeId, end: PreeditEnd) -> bool {
        let seat = self.event_seat();
        if !self.owns_text_session(root, seat, id)
            || !self.can_interact_for_seat(root, seat, id, Interaction::Edit)
        {
            return false;
        }
        let Some(edit) = self.text_edit_mut(id).filter(|edit| edit.is_editing()) else {
            return false;
        };
        if !edit.clear_mark() {
            if matches!(end, PreeditEnd::AwaitCommit) || edit.pending_ime_range().is_none() {
                return false;
            }
            edit.apply_document(false, edit.selection_state());
        }
        match end {
            PreeditEnd::AwaitCommit => {
                edit.ime_commit = ImeCommitState::Pending(edit.stamp_ime_range(edit.selection()));
            }
            PreeditEnd::Cancel => edit.advance_ime_epoch(ImeCommitState::Superseded),
            PreeditEnd::Settled => edit.advance_ime_epoch(ImeCommitState::Idle),
        }
        self.sync_text_draft(id);
        true
    }

    pub(crate) fn commit_text(
        &mut self,
        root: NodeId,
        id: NodeId,
        text: &str,
        source: ChangeSource,
    ) -> bool {
        let Some(edit) = self.active_text_edit(id) else {
            return false;
        };
        if edit.composition_commit_range().is_some() {
            return self
                .capture_ime_commit(id)
                .is_some_and(|stamp| self.commit_ime_text(root, stamp, text, source));
        }
        matches!(edit.ime_commit, ImeCommitState::Idle) && self.insert_text(root, id, text, source)
    }

    /// Captures the current marked or pending range when queuing an IME composition commit.
    pub fn capture_ime_commit(&self, id: NodeId) -> Option<ImeCommitStamp> {
        let owner = self.active_text_edit(id)?.owner()?;
        self.capture_ime_commit_for_seat(owner.surface.node, self.event_seat(), id)
    }

    pub(crate) fn capture_ime_commit_for_seat(
        &self,
        root: NodeId,
        seat: SeatId,
        id: NodeId,
    ) -> Option<ImeCommitStamp> {
        if !self.owns_text_session(root, seat, id) {
            return None;
        }
        let edit = self.active_text_edit(id)?;
        let range = edit.composition_commit_range()?;
        edit.validate_ime_range(range)?;
        Some(ImeCommitStamp {
            input: self.text_input_stamp(root, seat, id)?,
            range,
        })
    }

    /// Commits only the composition that was current when the stamp was captured.
    #[must_use]
    pub fn commit_ime_text(
        &mut self,
        root: NodeId,
        stamp: ImeCommitStamp,
        text: &str,
        source: ChangeSource,
    ) -> bool {
        let id = stamp.editor();
        let seat = stamp.seat();
        if self.capture_ime_commit_for_seat(root, seat, id) != Some(stamp) {
            return false;
        }
        self.with_input_origin(root, seat, |tree| {
            let settled = if text.is_empty() {
                tree.clear_preedit(root, id, PreeditEnd::Settled)
            } else {
                tree.replace_draft(
                    root,
                    id,
                    stamp.range.range.start..stamp.range.range.end,
                    text,
                    source,
                    (EditKind::Isolated, ChangeReason::ImeCommit),
                )
            };
            if settled {
                tree.finish_dispatched_composition(id);
            }
            settled
        })
    }

    /// Inserts ordinary text at the editor's current selection.
    #[must_use]
    pub fn insert_text(
        &mut self,
        root: NodeId,
        id: NodeId,
        text: &str,
        source: ChangeSource,
    ) -> bool {
        let Some(range) = self.active_text_edit(id).map(TextEditState::selection) else {
            return false;
        };
        let kind = if text.graphemes(true).nth(1).is_some() {
            EditKind::Isolated
        } else {
            EditKind::Typing
        };
        self.replace_draft(root, id, range, text, source, (kind, ChangeReason::Typing))
    }

    accessors! {
        /// Identifies the current IME generation for an editor. Native hosts reject payloads from a retired generation.
        pub fn text_ime_epoch(&self, id: NodeId) -> Option<u64> = self.current_text_edit(id).map(|edit| edit.ime_epoch);
        /// Retires the marked text and any pending commit when the native input method ends its session.
        pub fn discard_text_preedit(&mut self, root: NodeId, id: NodeId) -> bool = {
            if !self.clear_preedit(root, id, PreeditEnd::Settled) { return false; }
            self.finish_dispatched_composition(id);
            true
        };
        /// Admits commit-only payloads from a newly enabled native input method.
        pub fn resume_text_ime(&mut self, root: NodeId, id: NodeId) -> () = self.resume_text_ime_for_seat(root, self.event_seat(), id);
        pub(crate) fn resume_text_ime_for_seat(&mut self, root: NodeId, seat: SeatId, id: NodeId) -> () = {
            if self.focused_text_editor(root, seat) == Some(id) && self.window_has_focus(root)
                && self.can_interact_for_seat(root, seat, id, Interaction::Edit)
                && let Some(edit) = self.text_edit_mut(id)
                && matches!(edit.ime_commit, ImeCommitState::Superseded | ImeCommitState::Retired)
            {
                edit.resume_ime();
                self.clear_dispatched_composition_for_seat(seat, id);
            }
        };
        /// Returns the focused editor's candidate area using the current layout.
        pub fn ime_query(&self, root: NodeId, text: &mut TextLayoutCache) -> Option<ImeQuery> = {
            if !self.window_has_focus(root) { return None; }
            let seat = self.event_seat();
            let node = self.focused_text_editor(root, seat)?;
            if !self.can_interact_for_seat(root, seat, node, Interaction::Edit) { return None; }
            let edit = self.active_text_edit(node)?;
            let view = text.editor_view(self, root, node)?;
            let marked = edit.marked_range();
            let caret = edit.caret();
            let world = self.content_to_surface(node)?;
            let candidate = edit.range_bounds(&view.geometry, marked.clone().unwrap_or(caret..caret))
                .translated(view.origin);
            let content_clip = if self.text_projection(node).is_some_and(|sample| sample.glide.is_some()) {
                view.content
            } else {
                self.text_snap(node).map_or(view.content, |snap| snap.rect(view.content))
            };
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
        /// Reveals the focused editor after a viewport change. For a multiline editor, reveal
        /// the caret so a keyboard occlusion can leave part of the editor outside the viewport.
        pub fn reveal_focused_text_input(&mut self, root: NodeId, text: &mut TextLayoutCache) -> bool = {
            let seat = self.event_seat();
            let Some(node) = self.focused_text_editor(root, seat) else { return false; };
            if !self.window_has_focus(root) || !self.can_interact_for_seat(root, seat, node, Interaction::Edit) {
                return false;
            }
            let Some(edit) = self.active_text_edit(node) else { return false; };
            if !edit.config().is_some_and(|config| config.multiline) {
                return self.scroll_into_view(root, node);
            }
            let Some(view) = text.editor_view(self, root, node) else { return false; };
            let caret = edit.caret();
            let rect = edit.range_bounds(&view.geometry, caret..caret).translated(view.origin);
            self.reveal_in_scroll_ancestors(root, node, rect)
        };
        /// Returns the current selection as ordered UTF-16 endpoints, or a collapsed caret range.
        pub fn selected_range_utf16(&self, id: NodeId) -> Option<Utf16Range> = {
            let edit = self.text_edit(id)?;
            Some(edit.to_utf16(edit.selection()))
        };
        /// Returns the active composition range of the current editor occupant in UTF-16 units.
        pub fn marked_range_utf16(&self, id: NodeId) -> Option<Utf16Range> = {
            let edit = self.current_text_edit(id)?;
            Some(edit.to_utf16(edit.marked_range()?))
        };
        /// Borrows the requested draft slice if the UTF-16 endpoints are valid and the editor is unmasked.
        pub fn text_for_range_utf16(&self, id: NodeId, range: Utf16Range) -> Option<&str> = {
            if self.secret_text(id) { return None; }
            let edit = self.text_edit(id)?;
            edit.draft().get(edit.utf16_byte_range(range)?)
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
        pub fn set_visual_text_selection_utf16(&mut self, id: NodeId, [anchor, focus]: [(usize, super::Affinity); 2]) -> bool = {
            let Some(revision) = self.text_edit(id).map(TextEditState::doc_revision) else { return false; };
            self.validate_and_apply_text_selection(id, revision, anchor, focus)
        };
        /// Replaces a UTF-16 range in an active editor on the supplied surface. Keyboard
        /// input over the IME-owned range commits composition. Other edits require grapheme boundaries.
        #[must_use]
        pub fn replace_text_in_range_utf16(&mut self, root: NodeId, id: NodeId, range: Utf16Range, text: &str, source: ChangeSource) -> bool = {
            let Some(edit) = self.active_text_edit(id) else { return false; };
            let Some(range) = edit.utf16_byte_range(range) else { return false; };
            let owned = if edit.composing() { edit.marked_range() } else { edit.pending_ime_range() };
            let reason = if source == ChangeSource::Keyboard && owned.as_ref() == Some(&range) {
                ChangeReason::ImeCommit
            } else {
                if edit.composing() || ![range.start, range.end].into_iter().all(|byte| is_grapheme_boundary(edit.draft(), byte)) {
                    return false;
                }
                ChangeReason::Typing
            };
            let settled = self.replace_draft(root, id, range, text, source, (EditKind::Isolated, reason));
            if settled && reason == ChangeReason::ImeCommit {
                self.finish_dispatched_composition(id);
            }
            settled
        };
        /// Returns surface-space geometry for a UTF-16 range using the current layout.
        pub fn bounds_for_range_utf16(&self, id: NodeId, range: Utf16Range, text: &mut TextLayoutCache) -> Option<Rect> = {
            let edit = self.text_edit(id)?;
            let bytes = edit.utf16_byte_range(range)?;
            let view = text.editor_view(self, self.interaction_root(id), id)?;
            let area = edit.range_bounds(&view.geometry, bytes).translated(view.origin);
            self.content_to_surface(id)?.bounds(area)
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
            .current_text_edit(id)
            .filter(|edit| !edit.composing())
            .and_then(|edit| {
                let range = edit.utf16_byte_range(range)?;
                [range.start, range.end]
                    .into_iter()
                    .all(|byte| is_grapheme_boundary(edit.draft(), byte))
                    .then(|| edit.stamp_range(range))
            })
        else {
            return false;
        };
        let source = ChangeSource::Programmatic;
        if !self.begin_text(root, id) {
            return false;
        }
        let Some(range) = self
            .current_text_edit(id)
            .and_then(|edit| edit.validate_range(range))
        else {
            return false;
        };
        if !self.replace_draft(
            root,
            id,
            range,
            replacement,
            source,
            (EditKind::Isolated, ChangeReason::Typing),
        ) {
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
    if range.start > range.end {
        return None;
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        InputEvent, KeyCode, KeyStroke,
        text::edit::tests::{bind, editor},
    };

    fn preedit(tree: &mut UiTree, id: NodeId, text: &str, selected: Option<Utf16Range>) -> bool {
        tree.dispatch(
            id,
            InputEvent::ImePreedit {
                text: text.into(),
                selection_utf16: selected,
            },
            Default::default(),
        )
        .consumed
    }

    #[test]
    fn inline_authoritative_updates_and_changing_preedit_do_not_allocate() {
        use smol_str::SmolStr;

        let (mut tree, id) = editor("");
        let mut edit = TextEditState::default();
        let authoritative = SmolStr::new_static("abcdefghijklmnopqrstuvwx");
        let allocations = allocation_counter::measure(|| {
            edit.sync_external_authoritative(authoritative);
            assert_eq!(edit.draft().len(), 24);
            edit.update_mark(0..24, "🦀🦀🦀🦀🦀🦀", None);
            assert_eq!(edit.draft(), "🦀🦀🦀🦀🦀🦀");
            assert!(edit.clear_mark());
            for candidate in ["甲", "乙", "丙", "丁"] {
                assert!(preedit(&mut tree, id, candidate, None));
                assert_eq!(tree.text_edit(id).unwrap().draft(), candidate);
            }
            assert!(tree.discard_text_preedit(id, id));
        });
        assert_eq!((allocations.count_total, allocations.bytes_total), (0, 0));
    }

    #[test]
    fn dispatch_reuses_the_incoming_text_for_full_draft_preedits_at_24_bytes() {
        use smol_str::SmolStr;

        let (mut tree, id) = editor("");
        let authoritative = SmolStr::new("abcdefghijklmnopqrstuvwx");
        let candidates = [
            SmolStr::new("春夏秋冬春夏秋冬"),
            SmolStr::new("🦀🦀🦀🦀🦀🦀"),
        ];
        let allocation = allocation_counter::measure(|| {
            tree.set_text_authoritative(id, authoritative.clone())
                .unwrap();
            assert_eq!(tree.text_edit(id).unwrap().draft(), authoritative.as_str());
            tree.set_text_authoritative(id, "").unwrap();
            for candidate in &candidates {
                assert_eq!(candidate.len(), 24);
                let result = tree.dispatch(
                    id,
                    InputEvent::ImePreedit {
                        text: candidate.clone(),
                        selection_utf16: None,
                    },
                    Default::default(),
                );
                assert!(result.consumed);
                assert_eq!(tree.text_edit(id).unwrap().draft(), candidate.as_str());
                assert_eq!(tree.text_content(id).unwrap().as_str(), candidate.as_str());
            }
            assert!(tree.discard_text_preedit(id, id));
        });
        assert_eq!((allocation.count_total, allocation.bytes_total), (0, 0));
    }

    #[test]
    fn window_blur_cancels_preedit_but_preserves_nested_undo_groups() {
        let (mut tree, id) = editor("base");
        assert!(tree.begin_undo_group(id));
        assert!(tree.insert_text(id, id, "a", ChangeSource::Keyboard));
        assert!(tree.begin_undo_group(id));
        assert!(preedit(&mut tree, id, "編", None));
        let _ = tree.dispatch(id, InputEvent::WindowFocus(false), Default::default());
        assert_eq!(tree.text_edit(id).unwrap().draft(), "basea");
        assert!(tree.marked_range_utf16(id).is_none());
        let _ = tree.dispatch(id, InputEvent::WindowFocus(true), Default::default());
        assert!(tree.insert_text(id, id, "b", ChangeSource::Keyboard));
        assert!(tree.end_undo_group(id));
        assert!(tree.end_undo_group(id));
        assert!(!tree.end_undo_group(id));
        let undo = KeyStroke::logical(
            KeyCode::Character("z".into()),
            tree.shortcut_platform().primary_modifiers(),
        );
        assert!(tree.edit_history_key(id, id, &undo));
        assert_eq!(tree.text_edit(id).unwrap().draft(), "base");
    }

    #[test]
    fn revision_and_epoch_guard_a_deferred_commit() {
        let (mut tree, id) = editor("x😀y");
        bind(&mut tree, id, CommitPolicy::Session);
        assert!(tree.set_text_selection_utf16(id, [3, 1]));
        assert!(preedit(&mut tree, id, "文", None));
        let mark_revision = tree.text_edit(id).unwrap().doc_revision();
        assert!(preedit(&mut tree, id, "", None));
        let restored = tree.text_edit(id).unwrap();
        assert!(restored.doc_revision() > mark_revision);
        assert_eq!(restored.draft(), "x😀y");
        assert_eq!(tree.selected_range_utf16(id), Some(Utf16Range::new(1, 3)));
        assert!(tree.pending_actions().is_empty());
        let pending = tree.capture_ime_commit(id).expect("pending composition");

        let stroke = KeyStroke::logical(KeyCode::Home, Default::default());
        assert!(
            tree.dispatch(
                id,
                InputEvent::KeyDown {
                    stroke,
                    repeat: false
                },
                Default::default()
            )
            .consumed
        );
        assert_eq!(tree.selected_range_utf16(id), Some(Utf16Range::new(0, 0)));
        let edit = tree.text_edit(id).unwrap();
        let revision = edit.doc_revision();
        let selection = edit.visual_selection();
        assert_ne!(tree.text_ime_epoch(id), Some(pending.range.epoch));
        assert!(!tree.commit_ime_text(id, pending, "late", ChangeSource::Keyboard));
        assert!(
            !tree
                .dispatch(
                    id,
                    InputEvent::TextCommit("late".into()),
                    Default::default()
                )
                .consumed
        );
        assert!(!tree.discard_text_preedit(id, id));
        let edit = tree.text_edit(id).unwrap();
        assert_eq!(edit.doc_revision(), revision);
        assert_eq!(edit.draft(), "x😀y");
        assert_eq!(edit.visual_selection(), selection);
        assert!(tree.pending_actions().is_empty());

        assert!(tree.insert_text(id, id, "n", ChangeSource::Keyboard));
        assert_eq!(tree.text_edit(id).unwrap().draft(), "nx😀y");
        assert!(preedit(&mut tree, id, "新", None));
        assert!(preedit(&mut tree, id, "", None));
        let fresh = tree.capture_ime_commit(id).expect("new composition");
        assert!(!tree.commit_ime_text(id, pending, "late", ChangeSource::Keyboard));
        assert!(tree.commit_ime_text(id, fresh, "新", ChangeSource::Keyboard));
        assert!(!tree.commit_ime_text(id, fresh, "again", ChangeSource::Keyboard));
        assert_eq!(tree.text_edit(id).unwrap().draft(), "n新x😀y");
    }

    #[test]
    fn cancel_rejects_a_mark_owned_by_another_epoch_or_revision() {
        let (mut tree, id) = editor("a😀");
        assert!(preedit(&mut tree, id, "語", None));
        let edit = &mut tree.text_edits[id];
        let revision = edit.doc_revision();
        let selection = edit.visual_selection();
        let mark = &mut edit.document.composition.as_mut().unwrap().owned;
        let valid = *mark;
        mark.epoch -= 1;
        assert!(!tree.discard_text_preedit(id, id));
        let mark = &mut tree.text_edits[id]
            .document
            .composition
            .as_mut()
            .unwrap()
            .owned;
        *mark = valid;
        mark.range.doc_revision.0 -= 1;
        assert!(!tree.discard_text_preedit(id, id));
        assert!(!tree.commit_text(id, id, "late", ChangeSource::Keyboard));
        let edit = tree.text_edit(id).unwrap();
        assert_eq!(edit.draft(), "a😀語");
        assert_eq!(edit.visual_selection(), selection);
        assert_eq!(edit.doc_revision(), revision);
        assert!(tree.pending_actions().is_empty());
        tree.text_edits[id]
            .document
            .composition
            .as_mut()
            .unwrap()
            .owned = valid;
        assert!(tree.discard_text_preedit(id, id));
        assert_eq!(tree.text_edit(id).unwrap().draft(), "a😀");
    }

    #[test]
    fn recycled_editor_admits_preedit_after_native_ime_enable() {
        let (mut tree, id) = editor("A");
        assert!(preedit(&mut tree, id, "旧", None));
        let epoch = tree.text_ime_epoch(id);
        assert!(tree.retire_occupant(id).is_some());
        tree.retire_text_occupant(id);
        tree.set_text_authoritative(id, "B").unwrap();
        tree.set_text_editing(id, true);
        assert_ne!(tree.text_ime_epoch(id), epoch);

        let revision = tree.text_edit(id).unwrap().doc_revision();
        assert!(!preedit(&mut tree, id, "旧", None));
        assert!(!tree.commit_text(id, id, "旧", ChangeSource::Keyboard));
        assert!(!tree.discard_text_preedit(id, id));
        assert_eq!(tree.text_edit(id).unwrap().doc_revision(), revision);
        assert_eq!(tree.text_edit(id).unwrap().draft(), "B");

        tree.resume_text_ime(id, id);
        assert!(preedit(&mut tree, id, "新", None));
        assert!(tree.commit_text(id, id, "新", ChangeSource::Keyboard));
        assert_eq!(tree.text_edit(id).unwrap().draft(), "B新");
    }

    #[test]
    fn ime_rejects_split_surrogates_and_selects_whole_combining_clusters() {
        let (mut tree, id) = editor("e");
        let revision = tree.text_edit(id).unwrap().doc_revision();
        assert!(!preedit(&mut tree, id, "😀", Some(Utf16Range::new(1, 2))));
        assert_eq!(tree.text_edit(id).unwrap().doc_revision(), revision);
        assert!(preedit(
            &mut tree,
            id,
            "\u{301}😀",
            Some(Utf16Range::new(0, 1))
        ));
        assert_eq!(tree.marked_range_utf16(id), Some(Utf16Range::new(1, 4)));
        assert_eq!(tree.selected_range_utf16(id), Some(Utf16Range::new(0, 2)));
        assert!(preedit(
            &mut tree,
            id,
            "\u{301}😀",
            Some(Utf16Range::new(1, 1))
        ));
        assert_eq!(tree.selected_range_utf16(id), Some(Utf16Range::new(2, 2)));
        assert!(tree.discard_text_preedit(id, id));
        assert_eq!(tree.text_edit(id).unwrap().draft(), "e");
        assert_eq!(tree.selected_range_utf16(id), Some(Utf16Range::new(1, 1)));
    }

    #[test]
    fn escape_owns_repeat_and_release_after_cancelling_preedit() {
        let (mut tree, id) = editor("base");
        assert!(preedit(&mut tree, id, "仮", None));
        let epoch_before = tree.text_ime_epoch(id).unwrap();
        let stroke = KeyStroke::logical(KeyCode::Escape, Default::default());
        for event in [
            InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            },
            InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: true,
            },
            InputEvent::KeyUp { stroke },
        ] {
            let result = tree.dispatch(id, event, Default::default());
            assert!(result.consumed && result.ime_owned);
            assert_eq!(tree.text_edit(id).unwrap().draft(), "base");
            assert!(tree.marked_range_utf16(id).is_none());
            assert!(tree.pending_actions().is_empty());
        }
        assert!(tree.text_ime_epoch(id).unwrap() > epoch_before);
        assert!(!tree.text_commit_is_ime(id));
        assert!(preedit(&mut tree, id, "新", None));
        assert!(tree.commit_text(id, id, "新", ChangeSource::Keyboard));
        assert_eq!(tree.text_edit(id).unwrap().draft(), "base新");
    }
}
