use std::ops::Range;
use std::time::{Duration, Instant};

use fret_core::{
    ChangeSource, ImePurpose, ImeQuery, InputEvent, KeyCode, NodeId, OccupantId, SeatId,
    SurfaceMapping, TreeId, Utf16Range, behaviors::Interaction, semantics::SemanticsFlags,
    text::DocRevision,
};
use winit::event::Ime;

use super::super::{
    HostedSurface,
    input::{ime_input, native_ime_consumes_terminating_key},
};
#[cfg(test)]
use super::{CaretClock, SurfaceCoordinates};
use super::{NativeWindow, window_seam::PlatformWindowSeam};
use crate::SurfaceId;
use crate::{HostSessionDriver, PlatformEffect};

/// Candidate rectangles sent to the platform use window logical pixels.
#[derive(Debug, PartialEq)]
pub(in crate::session) enum ImeUpdate {
    Enable([f64; 4]),
    Disable,
    CursorArea([f64; 4]),
    Surrounding {
        text: String,
        cursor: usize,
        anchor: usize,
    },
}

#[derive(Clone, Copy)]
struct ImeArea {
    physical: [f32; 4],
    dpi: f32,
}

impl ImeArea {
    fn window_logical(self) -> [f64; 4] {
        self.physical
            .map(|pixel| f64::from(pixel) / f64::from(self.dpi))
    }

    fn needs_update(self, last: Self) -> bool {
        // A fractional DPI conversion can make a one-pixel delta appear smaller.
        self.dpi != last.dpi
            || self
                .physical
                .into_iter()
                .zip(last.physical)
                .any(|(current, previous)| (current - previous).abs() >= 1.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ImeTarget {
    surface: SurfaceId,
    tree: TreeId,
    node: NodeId,
    identity: u64,
    focus_revision: u64,
    epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::session) struct ImeSessionStamp {
    surface: SurfaceId,
    occupant: OccupantId,
    ime_session_epoch: u64,
    doc_revision: DocRevision,
}

#[derive(PartialEq, Eq)]
struct SurroundingSnapshot {
    stamp: ImeSessionStamp,
    excerpt: Range<usize>,
    selection: Range<usize>,
    caret: usize,
}

impl SurroundingSnapshot {
    fn new(stamp: ImeSessionStamp, ui: &HostedSurface) -> Option<Self> {
        let node = stamp.occupant.node;
        // The core editor owns the marked range through its commit or cancellation.
        if ui.tree.text_commit_is_ime(node) {
            return None;
        }
        let edit = ui.tree.text_edit(node)?;
        let draft = edit.draft();
        let selection = edit.selection();
        let spare = super::window_seam::IME_SURROUNDING_MAX_BYTES.checked_sub(selection.len())?;
        let start = draft.ceil_char_boundary(selection.start.saturating_sub(spare / 2));
        let end = draft.floor_char_boundary(selection.end.saturating_add(spare - spare / 2));
        Some(Self {
            stamp,
            excerpt: start..end,
            selection,
            caret: edit.caret(),
        })
    }

    fn update(&self, ui: &HostedSurface) -> Option<ImeUpdate> {
        let draft = ui.tree.text_edit(self.stamp.occupant.node)?.draft();
        let anchor = if self.caret == self.selection.start {
            self.selection.end
        } else {
            self.selection.start
        };
        Some(ImeUpdate::Surrounding {
            text: draft.get(self.excerpt.clone())?.to_owned(),
            cursor: self.caret - self.excerpt.start,
            anchor: anchor - self.excerpt.start,
        })
    }

    fn delete(&self, ui: &mut HostedSurface, before: usize, after: usize) -> Option<()> {
        let start = self.selection.start.checked_sub(before)?;
        let end = self.selection.end.checked_add(after)?;
        if start < self.excerpt.start || end > self.excerpt.end || (before == 0 && after == 0) {
            return None;
        }
        let node = self.stamp.occupant.node;
        let edit = ui.tree.text_edit(node)?;
        let revision = edit.content_revision();
        let draft = edit.draft();
        let start_utf16 = draft.get(..start)?.encode_utf16().count();
        let end_utf16 = start_utf16 + draft.get(start..end)?.encode_utf16().count();
        let selected = draft.get(self.selection.clone())?.to_owned();
        let selection_end = start_utf16 + selected.encode_utf16().count();
        let selection = if self.caret == self.selection.start {
            [selection_end, start_utf16]
        } else {
            [start_utf16, selection_end]
        };
        if !ui.tree.replace_text_in_range_utf16(
            ui.root,
            node,
            Utf16Range::new(start_utf16, end_utf16),
            &selected,
            ChangeSource::Keyboard,
        ) {
            return None;
        }
        if !selected.is_empty() {
            let _ = ui.tree.set_text_selection_utf16(node, selection);
        }
        ui.notify_text_change(node, Some(revision), ChangeSource::Keyboard);
        Some(())
    }
}

impl ImeTarget {
    fn current(surface: SurfaceId, ui: &HostedSurface) -> Option<Self> {
        let tree = &ui.tree;
        let node = tree.focused()?;
        if !tree.window_has_focus(ui.root)
            || !tree.is_text_editing(node)
            || !tree.can_interact_in(ui.root, node, Interaction::Edit)
            || tree
                .text_edit(node)?
                .config()
                .is_some_and(|config| config.ime_purpose == ImePurpose::Password)
            || tree.semantic_flags(node).contains(SemanticsFlags::SECRET)
        {
            return None;
        }
        Some(Self {
            surface,
            tree: tree.id(),
            node,
            identity: tree.semantics_id(node),
            focus_revision: tree.focus_revision_for_seat(SeatId::PRIMARY),
            epoch: tree.text_ime_epoch(node)?,
        })
    }
}

#[derive(Default, Clone, Copy)]
enum ImeEventState {
    #[default]
    AwaitingEnable,
    Active,
    Disabled {
        allow_commit: bool,
        needs_reenable: bool,
    },
}

#[derive(Default)]
struct ImeEscape {
    ending: Option<(ImeTarget, Instant)>,
    held: bool,
}

impl ImeEscape {
    const HANDOFF: Duration = Duration::from_millis(120);

    fn observe(&mut self, target: ImeTarget, ime: &Ime, marked: bool, now: Instant, os: &str) {
        if native_ime_consumes_terminating_key(os, ime)
            || matches!(ime, Ime::Disabled)
            || matches!(ime, Ime::Preedit(text, _) if !text.is_empty())
        {
            self.ending = None;
        } else if marked && matches!(ime, Ime::Preedit(..) | Ime::Commit(_)) {
            self.ending = Some((target, now + Self::HANDOFF));
        }
    }

    fn consume(
        &mut self,
        target: Option<ImeTarget>,
        event: &InputEvent,
        pending_commit: bool,
        now: Instant,
    ) -> bool {
        match event {
            InputEvent::KeyUp { stroke } if stroke.key == KeyCode::Escape => {
                std::mem::take(&mut self.held)
            }
            InputEvent::KeyDown { stroke, repeat } => {
                let ending = self.ending.take();
                if stroke.key != KeyCode::Escape || stroke.modifiers.shortcut() {
                    return false;
                }
                if *repeat {
                    return self.held;
                }
                self.held = ending.is_some_and(|(owner, deadline)| {
                    target == Some(owner) && (pending_commit || now < deadline)
                });
                self.held
            }
            _ => false,
        }
    }
}

#[derive(Default)]
pub(super) struct ImeCache {
    last_ime_allowed: bool,
    events: ImeEventState,
    target: Option<ImeTarget>,
    occupant: Option<OccupantId>,
    ime_session_epoch: u64,
    draining: bool,
    last_sent_ime_area: Option<ImeArea>,
    surrounding: Option<SurroundingSnapshot>,
    escape: ImeEscape,
}

impl ImeCache {
    fn sync_target(
        &mut self,
        target: Option<ImeTarget>,
        query: Option<ImeQuery>,
        mapping: SurfaceMapping,
        mut send: impl FnMut(ImeUpdate) -> bool,
    ) {
        let target = target.filter(|_| {
            query
                .as_ref()
                .is_some_and(|query| query.purpose != ImePurpose::Password)
        });
        if self.target != target {
            self.ime_session_epoch += 1;
            self.sync(None, 1.0, &mut send);
            self.target = target;
        }
        self.sync_for_window(query, mapping, send);
    }

    fn sync_for_window(
        &mut self,
        query: Option<ImeQuery>,
        mapping: SurfaceMapping,
        send: impl FnMut(ImeUpdate) -> bool,
    ) {
        let query = query.map(|mut query| {
            query.cursor_area = mapping.physical_rect(query.cursor_area);
            query
        });
        self.sync(query, mapping.dpi(), send);
    }

    fn sync(&mut self, query: Option<ImeQuery>, dpi: f32, mut send: impl FnMut(ImeUpdate) -> bool) {
        let Some(query) = query.filter(|query| query.purpose != ImePurpose::Password) else {
            self.events = ImeEventState::AwaitingEnable;
            self.escape.ending = None;
            if std::mem::take(&mut self.last_ime_allowed) {
                send(ImeUpdate::Disable);
            }
            self.invalidate_cursor_area();
            self.surrounding = None;
            return;
        };
        let rect = query.cursor_area;
        let area = ImeArea {
            physical: [rect.x, rect.y, rect.width, rect.height.max(1.0)],
            dpi,
        };
        let reopen = matches!(
            self.events,
            ImeEventState::Disabled {
                needs_reenable: true,
                ..
            }
        );
        if reopen || !self.last_ime_allowed {
            if send(ImeUpdate::Enable(area.window_logical())) {
                self.last_ime_allowed = true;
                self.last_sent_ime_area = Some(area);
                self.surrounding = None;
                if let ImeEventState::Disabled { needs_reenable, .. } = &mut self.events {
                    *needs_reenable = false;
                }
            }
        } else if self
            .last_sent_ime_area
            .is_none_or(|last| area.needs_update(last))
        {
            let effects = HostSessionDriver::platform_effects(
                None,
                Some(area.window_logical()),
                false,
                false,
            );
            for effect in effects {
                if let PlatformEffect::SetImeCursorArea(rect) = effect
                    && send(ImeUpdate::CursorArea(rect))
                {
                    self.last_sent_ime_area = Some(area);
                }
            }
        }
    }

    fn publish_surrounding(
        &mut self,
        surface: SurfaceId,
        ui: &HostedSurface,
        send: impl FnOnce(ImeUpdate) -> bool,
    ) {
        let snapshot = self
            .stamp(surface, ui)
            .and_then(|stamp| SurroundingSnapshot::new(stamp, ui));
        if snapshot == self.surrounding {
            return;
        }
        let update = snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.update(ui))
            .unwrap_or(ImeUpdate::Surrounding {
                text: String::new(),
                cursor: 0,
                anchor: 0,
            });
        self.surrounding = send(update).then_some(snapshot).flatten();
    }

    fn delete_surrounding(
        &mut self,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        before: usize,
        after: usize,
    ) -> bool {
        let Some(snapshot) = &self.surrounding else {
            return false;
        };
        if !matches!(self.events, ImeEventState::Active)
            || self.stamp(surface, ui) != Some(snapshot.stamp)
            || ui.tree.text_commit_is_ime(snapshot.stamp.occupant.node)
            || snapshot.delete(ui, before, after).is_none()
        {
            return false;
        }
        self.surrounding = None;
        true
    }

    fn invalidate_cursor_area(&mut self) -> bool {
        self.last_sent_ime_area.take().is_some()
    }

    fn accepts_event(&mut self, event: &Ime) -> bool {
        if !self.last_ime_allowed || self.draining {
            return false;
        }
        let next = match (self.events, event) {
            (_, Ime::Enabled)
            | (ImeEventState::Active, Ime::Preedit(..) | Ime::Commit(_))
            | (
                ImeEventState::Disabled {
                    allow_commit: true, ..
                },
                Ime::Commit(_),
            ) => ImeEventState::Active,
            (ImeEventState::Disabled { .. }, Ime::Preedit(text, _)) if !text.is_empty() => {
                ImeEventState::Active
            }
            (ImeEventState::Active, Ime::Disabled) => ImeEventState::Disabled {
                allow_commit: true,
                needs_reenable: true,
            },
            _ => return false,
        };
        self.events = next;
        true
    }

    fn native_disabled(&mut self, target: ImeTarget) {
        if self.target != Some(target) {
            self.ime_session_epoch += 1;
            if let ImeEventState::Disabled { allow_commit, .. } = &mut self.events {
                *allow_commit = false;
            }
        }
        self.target = Some(target);
        self.surrounding = None;
        self.invalidate_cursor_area();
    }

    fn stamp(&self, surface: SurfaceId, ui: &HostedSurface) -> Option<ImeSessionStamp> {
        let target = self.target?;
        let occupant = self.occupant?;
        let doc_revision = ui.tree.text_edit(target.node)?.doc_revision();
        (!self.draining
            && self.last_ime_allowed
            && occupant.node == target.node
            && occupant.tree == target.tree
            && occupant.is_live_in(&ui.tree)
            && ImeTarget::current(surface, ui) == Some(target))
        .then_some(ImeSessionStamp {
            surface,
            occupant,
            ime_session_epoch: self.ime_session_epoch,
            doc_revision,
        })
    }

    fn admit_event(
        &mut self,
        surface: SurfaceId,
        ui: &HostedSurface,
        event: &Ime,
    ) -> Option<ImeSessionStamp> {
        let stamp = self.stamp(surface, ui)?;
        self.accepts_event(event).then_some(stamp)
    }

    fn retire(&mut self, mut send: impl FnMut(ImeUpdate) -> bool) {
        self.draining |= self.last_ime_allowed;
        if self.target.take().is_some() {
            self.ime_session_epoch += 1;
        }
        self.occupant = None;
        self.escape.ending = None;
        self.sync(None, 1.0, &mut send);
    }

    fn validate_target(
        &mut self,
        active: Option<(SurfaceId, &mut HostedSurface)>,
        send: impl FnMut(ImeUpdate) -> bool,
    ) -> bool {
        if self.target.is_none()
            || active
                .as_ref()
                .is_some_and(|(surface, ui)| self.stamp(*surface, ui).is_some())
        {
            return false;
        }
        if let Some((_, ui)) = active {
            self.discard_retired_preedit(ui);
        }
        self.retire(send);
        true
    }

    fn settle_target(
        &mut self,
        active: Option<(SurfaceId, &HostedSurface)>,
        query: Option<ImeQuery>,
        mapping: SurfaceMapping,
        platform: &(impl PlatformWindowSeam + ?Sized),
    ) {
        if self.draining {
            return;
        }
        let target = active.and_then(|(surface, ui)| ImeTarget::current(surface, ui));
        // A pending layout can temporarily make the candidate rectangle unavailable.
        if target.is_some() && target == self.target && query.is_none() {
            return;
        }
        self.occupant = active.and_then(|(_, ui)| ui.tree.occupant_id(target?.node));
        self.sync_target(target, query, mapping, |update| platform.ime_update(update));
        if platform.supports_surrounding_text()
            && let Some((surface, ui)) = active
        {
            self.publish_surrounding(surface, ui, |update| platform.ime_update(update));
        }
    }

    fn finish_event_batch(&mut self) -> bool {
        // Winit events carry no IME serial. Drain the disabled input context
        // before enabling a replacement target on a subsequent redraw.
        std::mem::take(&mut self.draining)
    }

    pub(super) fn discard_retired_preedit(&self, ui: &mut HostedSurface) {
        if let Some(target) = self.target
            && self.occupant.is_some_and(|id| id.is_live_in(&ui.tree))
            && ui.tree.text_ime_epoch(target.node) == Some(target.epoch)
        {
            let _ = ui.tree.discard_text_preedit(ui.root, target.node);
        }
    }

    fn disable_editor(&mut self, target: ImeTarget, ui: &mut HostedSurface, os: &str) {
        let _ = ui.tree.discard_text_preedit(ui.root, target.node);
        if native_ime_consumes_terminating_key(os, &Ime::Disabled) {
            ui.tree.finish_ime_key_sequence(ui.root);
        }
        if let Some(target) = ImeTarget::current(target.surface, ui) {
            self.native_disabled(target);
        }
    }

    fn owns_key(
        &mut self,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        event: &InputEvent,
        now: Instant,
    ) -> bool {
        let target = self
            .escape
            .ending
            .and_then(|_| ImeTarget::current(surface, ui));
        let pending_commit = target.is_some_and(|target| ui.tree.text_commit_is_ime(target.node));
        if !self.escape.consume(target, event, pending_commit, now) {
            return false;
        }
        if matches!(event, InputEvent::KeyDown { repeat: false, .. }) {
            if let Some(target) = target {
                let _ = ui.tree.discard_text_preedit(ui.root, target.node);
            }
            ui.tree.finish_ime_key_sequence(ui.root);
        }
        true
    }
}

#[cfg(test)]
mod ime_session_tests {
    mod recycle;

    use fret_core::{FocusMode, NodeKind, NodeStyle, UiTree, text::TextLayoutCache};

    use super::super::window_seam::tests::FakeWindow;
    use super::*;
    use crate::session::input::surface_input;

    const SURFACE: SurfaceId = SurfaceId::ROOT;

    fn editors() -> (HostedSurface, TextLayoutCache, [NodeId; 2]) {
        editors_with_text("first")
    }

    fn editors_with_text(first: &str) -> (HostedSurface, TextLayoutCache, [NodeId; 2]) {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let editors = [first, "second"].map(|label| {
            let editor = tree
                .spawn_child(
                    root,
                    NodeKind::Text(label.into()),
                    NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
                )
                .unwrap();
            tree.set_text_input(editor, Some(Default::default()));
            editor
        });
        tree.set_focus(Some(editors[0]));
        let mut ui = HostedSurface::new(tree, Default::default(), Default::default(), root);
        let mut text = TextLayoutCache::new();
        assert!(text.register_font_bytes(ttf_noto_sans::REGULAR) > 0);
        ui.layout(
            SurfaceCoordinates::new([240, 80], 1.0, 1.0).surface(),
            &mut text,
        );
        (ui, text, editors)
    }

    fn settle(
        cache: &mut ImeCache,
        ui: &HostedSurface,
        text: &mut TextLayoutCache,
    ) -> Vec<ImeUpdate> {
        let platform = FakeWindow::default();
        cache.settle_target(
            Some((SURFACE, ui)),
            ui.tree.ime_query(ui.root, text),
            SurfaceCoordinates::new([240, 80], 1.0, 1.0).mapping(),
            &platform,
        );
        platform.ime.into_inner()
    }

    fn enable(cache: &mut ImeCache, ui: &mut HostedSurface) -> ImeSessionStamp {
        let stamp = cache.admit_event(SURFACE, ui, &Ime::Enabled).unwrap();
        ui.tree.resume_text_ime(ui.root, stamp.occupant.node);
        stamp
    }

    #[test]
    fn surrounding_delete_validates_utf8_and_preserves_the_selection() {
        let (mut ui, mut text, [editor, _]) = editors_with_text("a🐱é中z");
        let mut cache = ImeCache::default();
        assert!(ui.tree.set_text_selection_utf16(editor, [4, 3]));
        assert!(
            settle(&mut cache, &ui, &mut text).contains(&ImeUpdate::Surrounding {
                text: "a🐱é中z".into(),
                cursor: 5,
                anchor: 7,
            })
        );
        assert!(!cache.delete_surrounding(SURFACE, &mut ui, 4, 3));
        enable(&mut cache, &mut ui);
        assert!(!cache.delete_surrounding(SURFACE, &mut ui, 1, 3));
        assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "a🐱é中z");
        assert!(cache.delete_surrounding(SURFACE, &mut ui, 4, 3));
        let edit = ui.tree.text_edit(editor).unwrap();
        assert_eq!(edit.draft(), "aéz");
        assert_eq!(edit.selection(), 1..3);
        assert_eq!(edit.caret(), 1);
        assert!(!cache.delete_surrounding(SURFACE, &mut ui, 1, 1));
    }

    #[test]
    fn surrounding_delete_requires_a_current_published_excerpt_and_idle_composition() {
        let limit = super::super::window_seam::IME_SURROUNDING_MAX_BYTES;
        let label = "é".repeat(limit);
        let (mut ui, mut text, [editor, next]) = editors_with_text(&label);
        let mut cache = ImeCache::default();
        assert!(ui.tree.set_text_selection_utf16(editor, [1, 1]));
        settle(&mut cache, &ui, &mut text);
        enable(&mut cache, &mut ui);
        cache.surrounding = None;
        cache.publish_surrounding(SURFACE, &ui, |_| false);
        assert!(!cache.delete_surrounding(SURFACE, &mut ui, 2, 0));

        cache.publish_surrounding(SURFACE, &ui, |update| {
            let ImeUpdate::Surrounding {
                text,
                cursor,
                anchor,
            } = update
            else {
                panic!("expected surrounding text");
            };
            assert_eq!([cursor, anchor], [2; 2]);
            assert!(text.len() <= limit);
            assert!(text.len() < label.len());
            true
        });
        assert!(!cache.delete_surrounding(SURFACE, &mut ui, 0, label.len() - 2));

        assert!(ui.tree.set_text_selection_utf16(editor, [2, 2]));
        assert!(!cache.delete_surrounding(SURFACE, &mut ui, 2, 0));
        cache.publish_surrounding(SURFACE, &ui, |_| true);
        let marked = Ime::Preedit("か".into(), None);
        assert!(cache.admit_event(SURFACE, &ui, &marked).is_some());
        surface_input(&mut ui, &ime_input(marked).unwrap(), |_| None);
        assert!(!cache.delete_surrounding(SURFACE, &mut ui, 2, 0));
        assert!(ui.tree.marked_range_utf16(editor).is_some());

        assert!(ui.tree.set_focus_in(ui.root, next));
        assert!(!cache.delete_surrounding(SURFACE, &mut ui, 2, 0));
        assert_eq!(ui.tree.text_edit(next).unwrap().draft(), "second");
    }

    #[test]
    fn platform_ime_handoff_drains_the_retired_editor_before_enabling_the_next() {
        let platform = FakeWindow::default();
        let (mut ui, mut text, [first, next]) = editors();
        let mut cache = ImeCache::default();
        let mut settle = |cache: &mut ImeCache, ui: &HostedSurface| {
            cache.settle_target(
                Some((SURFACE, ui)),
                ui.tree.ime_query(ui.root, &mut text),
                platform.coordinates(1.0).mapping(),
                &platform,
            );
        };
        settle(&mut cache, &ui);
        assert!(matches!(
            platform.ime.borrow_mut().drain(..).next(),
            Some(ImeUpdate::Enable(_))
        ));
        assert_eq!(enable(&mut cache, &mut ui).occupant.node, first);

        assert!(ui.tree.set_focus_in(ui.root, next));
        assert!(cache.validate_target(Some((SURFACE, &mut ui)), |update| {
            platform.ime_update(update)
        }));
        settle(&mut cache, &ui);
        assert_eq!(*platform.ime.borrow(), [ImeUpdate::Disable]);
        assert!(
            cache
                .admit_event(SURFACE, &ui, &Ime::Commit("late".into()))
                .is_none()
        );
        assert!(cache.finish_event_batch());
        settle(&mut cache, &ui);
        assert!(matches!(
            platform.ime.borrow().as_slice(),
            [
                ImeUpdate::Disable,
                ImeUpdate::Enable(_),
                ImeUpdate::Surrounding { .. }
            ]
        ));
        assert_eq!(enable(&mut cache, &mut ui).occupant.node, next);
    }

    #[test]
    fn native_ime_rejects_passwords_including_after_switching_from_a_public_editor() {
        use fret_core::text::TextEditConfig;

        let (mut ui, mut text, [public, password]) = editors();
        ui.tree.set_text_input(
            password,
            Some(TextEditConfig::default().with(|config| {
                config.ime_purpose = ImePurpose::Password;
            })),
        );
        let mut cache = ImeCache::default();
        assert!(
            settle(&mut cache, &ui, &mut text)
                .iter()
                .any(|update| matches!(update, ImeUpdate::Enable(_)))
        );
        let _ = enable(&mut cache, &mut ui);
        let commit = Ime::Commit("native composition".into());
        let preedit = Ime::Preedit("native composition".into(), None);
        assert!(cache.admit_event(SURFACE, &ui, &commit).is_some());

        assert!(ui.tree.set_focus_in(ui.root, password));
        let revision = ui.tree.text_edit(password).unwrap().doc_revision();
        let mut updates = Vec::new();
        assert!(cache.validate_target(Some((SURFACE, &mut ui)), |update| {
            updates.push(update);
            true
        }));
        assert_eq!(updates, [ImeUpdate::Disable]);
        assert!(cache.finish_event_batch());
        let updates = settle(&mut cache, &ui, &mut text);
        assert!(
            !updates
                .iter()
                .any(|update| matches!(update, ImeUpdate::Enable(_)))
        );
        assert!(cache.target.is_none());
        for event in [&Ime::Enabled, &preedit, &commit, &Ime::Disabled, &commit] {
            assert!(cache.admit_event(SURFACE, &ui, event).is_none());
        }
        assert_eq!(ui.tree.focused(), Some(password));
        assert!(ui.tree.is_text_editing(password));
        assert_eq!(
            ui.tree.text_edit(password).unwrap().doc_revision(),
            revision
        );
        assert!(ui.tree.text_edit(password).unwrap().draft() == "second");
        assert!(ui.tree.marked_range_utf16(password).is_none());

        assert!(ui.tree.set_focus_in(ui.root, public));
        assert!(
            settle(&mut cache, &ui, &mut text)
                .iter()
                .any(|update| matches!(update, ImeUpdate::Enable(_)))
        );
        assert_eq!(enable(&mut cache, &mut ui).occupant.node, public);
    }

    #[test]
    fn standalone_native_ime_commit_is_bound_to_the_admitted_document() {
        let (mut ui, mut text, [editor, _]) = editors();
        let mut cache = ImeCache::default();
        settle(&mut cache, &ui, &mut text);
        enable(&mut cache, &mut ui);
        let commit = Ime::Commit("🐱".into());
        let admitted = cache.admit_event(SURFACE, &ui, &commit).unwrap();
        let ime_epoch = ui.tree.text_ime_epoch(editor);

        assert!(ui.tree.set_text_selection_utf16(editor, [0, 2]));
        assert_eq!(ui.tree.text_ime_epoch(editor), ime_epoch);
        let current = cache.stamp(SURFACE, &ui).unwrap();
        assert_eq!(current.occupant, admitted.occupant);
        assert_eq!(current.ime_session_epoch, admitted.ime_session_epoch);
        assert_ne!(current, admitted);

        assert_eq!(cache.admit_event(SURFACE, &ui, &commit), Some(current));
        assert!(surface_input(&mut ui, &ime_input(commit).unwrap(), |_| None).consumed);
        assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "🐱rst");
    }

    #[test]
    fn native_ime_commit_revalidates_after_preflush_and_interception() {
        use crate::session::{HostApp, frame_input, input::prepare_native_input};
        use fret_base::UiSurfaceRuntime;

        struct App {
            editor: NodeId,
            change_in_flush: bool,
            change_in_intercept: bool,
            intercepts: usize,
        }

        impl HostApp for App {
            fn flush_surface_mounts(
                &mut self,
                surface: SurfaceId,
                runtime: &mut UiSurfaceRuntime<'_>,
            ) -> Result<(), fret_data::BlueprintError> {
                if self.change_in_flush {
                    assert!(
                        runtime
                            .frame
                            .tree
                            .set_text_selection_utf16(self.editor, [0, 2])
                    );
                }
                runtime.flush(self.frame_mounts(surface))
            }

            fn intercept_input(
                &mut self,
                _: SurfaceId,
                ui: &mut HostedSurface,
                _: &InputEvent,
            ) -> bool {
                self.intercepts += 1;
                if self.change_in_intercept {
                    assert!(ui.tree.set_text_selection_utf16(self.editor, [0, 2]));
                }
                false
            }
        }

        for (change_in_flush, change_in_intercept) in [(true, false), (false, true), (false, false)]
        {
            let (mut ui, mut text, [editor, _]) = editors();
            let mut cache = ImeCache::default();
            settle(&mut cache, &ui, &mut text);
            enable(&mut cache, &mut ui);
            let ime = Ime::Commit("X".into());
            let stamp = cache.admit_event(SURFACE, &ui, &ime).unwrap();
            let sample = ime_input(ime).unwrap().into();
            let input = frame_input(
                ui.root,
                SurfaceCoordinates::new([240, 80], 1.0, 1.0).surface(),
                0.0,
            );
            let mut app = App {
                editor,
                change_in_flush,
                change_in_intercept,
                intercepts: 0,
            };
            let admitted = prepare_native_input(
                &mut ui,
                (SURFACE, Some(input)),
                &sample,
                &mut text,
                &mut app,
                |ui| cache.stamp(SURFACE, ui) == Some(stamp),
                |app, ui| app.intercept_input(SURFACE, ui, &sample.event),
            )
            .unwrap();
            assert_eq!(app.intercepts, usize::from(!change_in_flush));
            assert_eq!(
                admitted,
                (!change_in_flush && !change_in_intercept).then_some(false)
            );
            if admitted.is_some() {
                assert!(surface_input(&mut ui, &sample.event, |_| None).consumed);
                assert!(ui.tree.text_edit(editor).unwrap().draft().contains('X'));
            } else {
                assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "first");
                assert_eq!(
                    cache.stamp(SURFACE, &ui).unwrap().ime_session_epoch,
                    stamp.ime_session_epoch
                );
            }
        }
    }

    #[test]
    fn changing_editors_and_refocusing_retires_admitted_and_unstamped_commits() {
        let (mut ui, mut text, [first, second]) = editors();
        let mut cache = ImeCache::default();
        let late = Ime::Commit("late".into());
        let late_preedit = Ime::Preedit("late".into(), None);
        assert!(
            settle(&mut cache, &ui, &mut text)
                .iter()
                .any(|update| matches!(update, ImeUpdate::Enable(_)))
        );
        let initial = enable(&mut cache, &mut ui);
        assert_eq!(cache.admit_event(SURFACE, &ui, &late), Some(initial));

        for target in [second, first] {
            ui.tree.set_focus(Some(target));
            assert!(cache.admit_event(SURFACE, &ui, &late).is_none());
            let mut updates = Vec::new();
            assert!(cache.validate_target(Some((SURFACE, &mut ui)), |update| {
                updates.push(update);
                true
            }));
            assert_eq!(updates, [ImeUpdate::Disable]);
            assert!(settle(&mut cache, &ui, &mut text).is_empty());
            assert!(cache.admit_event(SURFACE, &ui, &Ime::Enabled).is_none());
            assert!(cache.admit_event(SURFACE, &ui, &late).is_none());

            assert!(cache.finish_event_batch());
            assert!(
                settle(&mut cache, &ui, &mut text)
                    .iter()
                    .any(|update| matches!(update, ImeUpdate::Enable(_)))
            );
            assert!(cache.admit_event(SURFACE, &ui, &late_preedit).is_none());
            assert!(cache.admit_event(SURFACE, &ui, &late).is_none());
            let stamp = enable(&mut cache, &mut ui);
            assert_eq!(stamp.occupant.node, target);
            assert_ne!(cache.stamp(SURFACE, &ui), Some(initial));
        }

        let reopened = cache.stamp(SURFACE, &ui).unwrap();
        assert_eq!(reopened.occupant, initial.occupant);
        assert!(reopened.ime_session_epoch > initial.ime_session_epoch);
        let fresh = Ime::Commit("fresh".into());
        assert_eq!(cache.admit_event(SURFACE, &ui, &fresh), Some(reopened));
        assert!(surface_input(&mut ui, &ime_input(fresh).unwrap(), |_| None).consumed);
        assert!(ui.tree.text_edit(first).unwrap().draft().contains("fresh"));
        assert_eq!(ui.tree.text_edit(second).unwrap().draft(), "second");
    }

    #[test]
    fn recycled_editor_slot_rejects_its_previous_occupants_commit() {
        let (mut ui, mut text, [node, _]) = editors();
        let mut cache = ImeCache::default();
        settle(&mut cache, &ui, &mut text);
        let initial = enable(&mut cache, &mut ui);
        let late = Ime::Commit("retired".into());
        assert_eq!(cache.admit_event(SURFACE, &ui, &late), Some(initial));

        ui.tree.retire_occupant(node).unwrap();
        assert_eq!(ui.tree.focused(), Some(node));
        assert!(cache.admit_event(SURFACE, &ui, &late).is_none());
        let mut updates = Vec::new();
        assert!(cache.validate_target(Some((SURFACE, &mut ui)), |update| {
            updates.push(update);
            true
        }));
        assert_eq!(updates, [ImeUpdate::Disable]);

        assert!(cache.finish_event_batch());
        ui.tree.set_text_editing(node, true);
        settle(&mut cache, &ui, &mut text);
        assert!(cache.admit_event(SURFACE, &ui, &late).is_none());
        assert_eq!(ui.tree.text_edit(node).unwrap().draft(), "first");

        let current = enable(&mut cache, &mut ui);
        assert_eq!(current.occupant.node, initial.occupant.node);
        assert_ne!(current.occupant.epoch, initial.occupant.epoch);
        assert!(current.ime_session_epoch > initial.ime_session_epoch);
        assert_ne!(cache.stamp(SURFACE, &ui), Some(initial));
        let fresh = Ime::Commit("replacement".into());
        assert_eq!(cache.admit_event(SURFACE, &ui, &fresh), Some(current));
        assert!(surface_input(&mut ui, &ime_input(fresh).unwrap(), |_| None).consumed);
        assert!(
            ui.tree
                .text_edit(node)
                .unwrap()
                .draft()
                .contains("replacement")
        );
    }
}

impl NativeWindow {
    pub(in crate::session) fn delete_ime_surrounding(
        &mut self,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        before: usize,
        after: usize,
    ) -> bool {
        self.validate_ime_session(Some(ui));
        let changed = self.ime.delete_surrounding(surface, ui, before, after);
        if changed {
            self.request_redraw();
        }
        changed
    }

    pub(in crate::session) fn settle_ime(
        &mut self,
        mut ui: Option<&mut HostedSurface>,
        text: &mut fret_core::text::TextLayoutCache,
    ) {
        self.validate_ime_session(ui.as_deref_mut());
        if self.ime.draining {
            return;
        }
        let active = self.active.zip(ui.as_deref()).filter(|_| !self.retiring);
        let query = active.and_then(|(surface, ui)| {
            let target = ImeTarget::current(surface, ui);
            ui.tree.ime_query(ui.root, text).and_then(|mut query| {
                if target.is_none() && query.purpose != ImePurpose::Password {
                    return None;
                }
                if let Some(pane) = self.pane_placement {
                    query.cursor_area.x += pane.layout_bounds.x;
                    query.cursor_area.y += pane.layout_bounds.y;
                }
                Some(query)
            })
        });
        let mapping = self.input_mapping();
        self.ime
            .settle_target(active, query, mapping, self.window.as_ref());
    }

    pub(in crate::session) fn validate_ime_session(&mut self, ui: Option<&mut HostedSurface>) {
        let active = self.active.zip(ui).filter(|_| !self.retiring);
        let window = &self.window;
        if self
            .ime
            .validate_target(active, |update| window.ime_update(update))
        {
            self.request_redraw();
        }
    }

    pub(in crate::session) fn invalidate_ime_session(&mut self) {
        let window = &self.window;
        self.ime.retire(|update| window.ime_update(update));
    }

    pub(in crate::session) fn retire_ime_session(&mut self, ui: Option<&mut HostedSurface>) {
        if let Some(ui) = ui {
            self.ime.discard_retired_preedit(ui);
        }
        self.invalidate_ime_session();
    }

    pub(in crate::session) fn finish_ime_event_batch(&mut self) {
        if self.ime.finish_event_batch() && self.active.is_some() {
            self.request_redraw();
        }
    }

    pub(in crate::session) fn clear_ime_escape_handoff(&mut self) {
        self.ime.escape.ending = None;
    }

    pub(in crate::session) fn ime_owns_key(
        &mut self,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        event: &InputEvent,
    ) -> bool {
        self.validate_ime_session(Some(ui));
        let owned = self.ime.owns_key(surface, ui, event, Instant::now());
        if owned {
            self.validate_ime_session(Some(ui));
        }
        owned
    }

    pub(in crate::session) fn matches_ime_session(
        &self,
        stamp: ImeSessionStamp,
        ui: &HostedSurface,
    ) -> bool {
        self.active == Some(stamp.surface) && self.ime.stamp(stamp.surface, ui) == Some(stamp)
    }

    pub(in crate::session) fn matches_ime_owner(
        &self,
        stamp: ImeSessionStamp,
        ui: &HostedSurface,
    ) -> bool {
        self.active == Some(stamp.surface)
            && self.ime.stamp(stamp.surface, ui).is_some_and(|current| {
                current.occupant == stamp.occupant
                    && current.ime_session_epoch == stamp.ime_session_epoch
            })
    }

    pub(in crate::session) fn ime_event(
        &mut self,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        event: Ime,
    ) -> Option<(InputEvent, ImeSessionStamp)> {
        self.validate_ime_session(Some(ui));
        let stamp = self.ime.admit_event(surface, ui, &event)?;
        let target = self.ime.target?;
        self.ime.escape.observe(
            target,
            &event,
            ui.tree.marked_range_utf16(target.node).is_some(),
            Instant::now(),
            std::env::consts::OS,
        );
        match event {
            Ime::Enabled => {
                ui.tree.resume_text_ime(ui.root, target.node);
                self.invalidate_ime_area();
                self.request_redraw();
                None
            }
            Ime::Disabled => {
                self.ime.disable_editor(target, ui, std::env::consts::OS);
                self.request_redraw();
                None
            }
            _ => ime_input(event).map(|event| (event, stamp)),
        }
    }

    pub(in crate::session) fn invalidate_ime_area(&mut self) -> bool {
        self.ime.invalidate_cursor_area()
    }
}

#[cfg(test)]
#[path = "../../../tests/support/native_text.rs"]
mod native_text;
