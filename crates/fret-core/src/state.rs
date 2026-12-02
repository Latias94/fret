use std::iter::successors;

use bitflags::bitflags;
use smallvec::SmallVec;

use crate::{
    ChangeSource, DirtyFlags, NodeId, SeatId, UiTree, lifecycle::Transition,
    observe::InvalidationCause, semantics::SemanticsFlags as F,
};

bitflags! {
    /// Interaction and appearance states of a retained node.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct PseudoState: u16 {
        const HOVERED       = 1 << 0;
        const ACTIVE        = 1 << 1;
        const FOCUSED       = 1 << 2;
        const FOCUS_VISIBLE = 1 << 3;
        const DISABLED      = 1 << 4;
        const DRAG_OVER     = 1 << 5;
        const CHECKED       = 1 << 6;
        const SELECTED      = 1 << 7;
        const FOCUS_WITHIN  = 1 << 8;
        const INVALID       = 1 << 9;
        const READ_ONLY     = 1 << 10;
        const INDETERMINATE = 1 << 11;
        const OPEN          = 1 << 12;
        const EXITING       = 1 << 13;
        const ENGAGED       = 1 << 14;
        const FOCUS_VISIBLE_WITHIN = 1 << 15;
    }
}

use PseudoState as P;

/// A retained selector state and the interaction that produced it.
#[derive(Debug, Clone, Copy)]
pub struct PseudoChange {
    pub state: PseudoState,
    pub origin: (ChangeSource, SeatId),
}

#[derive(Debug, Default)]
pub(crate) struct PseudoWatch {
    pub(crate) states: PseudoState,
    pub(crate) pending: SmallVec<[PseudoChange; 2]>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FocusWithin {
    focused: usize,
    visible: usize,
}

pub(crate) const SEMANTIC_STATES: [(P, F); 7] = [
    (P::DISABLED, F::DISABLED),
    (P::READ_ONLY, F::READ_ONLY),
    (P::CHECKED, F::CHECKED),
    (P::SELECTED, F::SELECTED),
    (P::INDETERMINATE, F::MIXED),
    (P::OPEN, F::EXPANDED),
    (P::INVALID, F::INVALID),
];

const INHERITED: P = P::DISABLED.union(P::READ_ONLY);
const FROM_SOURCES: P = INHERITED
    .union(P::CHECKED)
    .union(P::SELECTED)
    .union(P::INDETERMINATE)
    .union(P::OPEN)
    .union(P::INVALID);
const SEMANTIC: P = FROM_SOURCES.union(P::FOCUSED).union(P::EXITING);

impl UiTree {
    /// Tracks changes to the state bits used by an authored selector on this node.
    pub fn watch_pseudo(&mut self, id: NodeId, states: PseudoState) {
        if states.is_empty() {
            self.pseudo_watches.remove(id);
        } else if self.kind(id).is_some()
            && let Some(watch) = self.pseudo_watches.entry(id)
        {
            watch.or_default().states = states;
        }
    }

    pub(crate) fn write_focus_pseudo(&mut self, id: NodeId, focus: PseudoState) {
        let mask = P::FOCUSED | P::FOCUS_VISIBLE | P::ENGAGED;
        let state = (self.pseudo_state(id) - mask) | (focus & mask);
        self.write_pseudo(id, state);
    }

    /// Sets local state. Authored semantics and ancestor state can also contribute effective bits.
    /// `FOCUS_WITHIN` and `FOCUS_VISIBLE_WITHIN` follow the focus of all seats.
    pub fn set_pseudo_state(&mut self, id: NodeId, flags: P, enabled: bool) {
        self.set_local_pseudo(id, flags, enabled);
    }

    /// Sets a control's checked or mixed state in one update.
    pub fn set_check_state(&mut self, id: NodeId, checked: Option<bool>) {
        let state = match checked {
            Some(true) => P::CHECKED,
            Some(false) => P::empty(),
            None => P::INDETERMINATE,
        };
        self.set_local_pseudo_mask(id, P::CHECKED | P::INDETERMINATE, state);
    }

    pub(crate) fn set_local_pseudo(&mut self, id: NodeId, flags: P, enabled: bool) -> bool {
        self.set_local_pseudo_mask(id, flags, if enabled { flags } else { P::empty() })
    }

    fn set_local_pseudo_mask(&mut self, id: NodeId, mask: P, enabled: P) -> bool {
        if self.kind(id).is_none() {
            return false;
        }
        let sourced = mask & FROM_SOURCES;
        let transient = mask - FROM_SOURCES - P::FOCUS_WITHIN - P::FOCUS_VISIBLE_WITHIN;
        let mut state = (self.pseudo_state(id) - transient) | (enabled & transient);

        let mut local_changed = false;
        if !sourced.is_empty() {
            let previous = self.local_pseudo.get(id).copied().unwrap_or_default();
            let local = (previous - sourced) | (enabled & sourced);
            local_changed = local != previous;
            if local_changed {
                if local.is_empty() {
                    self.local_pseudo.remove(id);
                } else {
                    self.local_pseudo.insert(id, local);
                }
                state = self.resolve_pseudo_sources(id, state);
            }
        }
        let changed = self.update_pseudo(id, state);
        self.retire_pseudo_input(id, changed);
        local_changed || !changed.is_empty()
    }

    pub(crate) fn locally_disabled(&self, id: NodeId) -> bool {
        self.pseudo_state(id).contains(P::DISABLED)
            && (self
                .local_pseudo
                .get(id)
                .is_some_and(|p| p.contains(P::DISABLED))
                || self
                    .authored_semantics(id)
                    .is_some_and(|s| s.flags.contains(F::DISABLED)))
    }

    pub(crate) fn state_parent(&self, id: NodeId) -> Option<NodeId> {
        self.layers.surface(id).or_else(|| self.route_parent(id))
    }

    pub(crate) fn state_parent_changed(&mut self, id: NodeId, previous: Option<NodeId>) {
        let count = self.focus_within.get(id).copied().unwrap_or_default();
        self.move_focus_counts(previous, self.state_parent(id), count);
        let changed = self.refresh_pseudo_sources(id);
        if changed.contains(P::READ_ONLY) && self.pseudo_state(id).contains(P::READ_ONLY) {
            self.on_lifecycle_transition(Transition::NodeReadOnly(id));
        }
    }

    pub(crate) fn refresh_pseudo_sources(&mut self, id: NodeId) -> P {
        self.update_pseudo(id, self.resolve_pseudo_sources(id, self.pseudo_state(id)))
    }

    pub(crate) fn refresh_text_pseudo(&mut self, id: NodeId) {
        let changed = self.refresh_pseudo_sources(id);
        self.retire_pseudo_input(id, changed);
    }

    fn resolve_pseudo_sources(&self, id: NodeId, state: P) -> P {
        let mut effective = state - FROM_SOURCES;
        effective |= self.local_pseudo.get(id).copied().unwrap_or_default();
        if let Some(semantics) = self.authored_semantics(id) {
            for (pseudo, flag) in SEMANTIC_STATES {
                if semantics.flags.contains(flag) {
                    effective.insert(pseudo);
                }
            }
        }
        if let Some(parent) = self.state_parent(id) {
            effective |= self.pseudo_state(parent) & INHERITED;
        }
        if self.is_text_selectable(id) && !self.is_text_input(id) {
            effective.insert(P::READ_ONLY);
        }
        if self.layers.contains(id) {
            effective.insert(P::OPEN);
        }
        effective
    }

    fn update_pseudo(&mut self, id: NodeId, state: P) -> P {
        let changed = self.write_pseudo(id, state);
        if changed.intersects(INHERITED) {
            let mut pending = SmallVec::<[NodeId; 16]>::new();
            self.push_state_children(id, &mut pending);
            while let Some(child) = pending.pop() {
                let state = self.resolve_pseudo_sources(child, self.pseudo_state(child));
                if self.write_pseudo(child, state).intersects(INHERITED) {
                    self.push_state_children(child, &mut pending);
                }
            }
        }
        changed
    }

    fn push_state_children(&self, id: NodeId, pending: &mut SmallVec<[NodeId; 16]>) {
        pending.extend(self.inline_children(id));
        pending.extend_from_slice(self.layers.roots_on(id));
    }

    fn write_pseudo(&mut self, id: NodeId, state: P) -> P {
        let changed = self.pseudo_state(id) ^ state;
        if changed.is_empty() {
            return changed;
        }
        if state.is_empty() {
            self.pseudo.remove(id);
        } else {
            self.pseudo.insert(id, state);
        }
        self.pseudo_dirty.insert(id);
        let (source, seat) = self.cue_origin();
        if let Some(watch) = self.pseudo_watches.get_mut(id)
            && changed.intersects(watch.states)
        {
            watch.pending.push(PseudoChange {
                state,
                origin: (source, seat),
            });
        }
        let mut dirty = DirtyFlags::PAINT;
        dirty.set(DirtyFlags::A11Y, changed.intersects(SEMANTIC));
        self.invalidate(id, dirty, InvalidationCause::Interaction);
        if changed.contains(P::DISABLED) && !self.layers.roots_on(id).is_empty() {
            self.invalidate_paint_order();
        }
        if changed.contains(P::EXITING)
            && let Some(parent) = self.route_parent(id)
        {
            self.mark_semantics(parent);
        }
        if changed.contains(P::INVALID) && state.contains(P::INVALID) {
            let _ = self.emit_cue(
                id,
                crate::CueTrigger::Invalid,
                source,
                seat,
                self.center(id),
            );
        }
        changed
    }

    pub(crate) fn retire_pseudo_input(&mut self, id: NodeId, changed: P) -> bool {
        let input = changed & (INHERITED | P::EXITING);
        if input.is_empty() {
            return false;
        }
        let entered = self.pseudo_state(id) & input;
        let transition = if entered.contains(P::DISABLED) {
            Some(Transition::NodeDisabled(id))
        } else if entered.contains(P::EXITING) {
            Some(Transition::NodeExiting(id))
        } else if entered.contains(P::READ_ONLY) {
            Some(Transition::NodeReadOnly(id))
        } else {
            None
        };
        if let Some(transition) = transition {
            self.on_lifecycle_transition(transition);
        }
        self.invalidate_pointer_geometry();
        true
    }

    pub(crate) fn move_focus_within(
        &mut self,
        old: Option<NodeId>,
        new: Option<NodeId>,
        visible: bool,
    ) {
        self.move_focus_counts(
            old,
            new,
            FocusWithin {
                focused: 1,
                visible: usize::from(visible),
            },
        );
    }

    pub(crate) fn move_visible_focus_within(&mut self, old: Option<NodeId>, new: Option<NodeId>) {
        self.move_focus_counts(
            old,
            new,
            FocusWithin {
                focused: 0,
                visible: 1,
            },
        );
    }

    fn move_focus_counts(&mut self, old: Option<NodeId>, new: Option<NodeId>, count: FocusWithin) {
        if old == new || count == FocusWithin::default() {
            return;
        }
        let chain = |start| successors(start, |&id| self.state_parent(id));
        let mut old: SmallVec<[NodeId; 16]> = chain(old).collect();
        let mut new: SmallVec<[NodeId; 16]> = chain(new).collect();
        // A shared ancestor keeps the same count and never needs a cascade update.
        while old.last().is_some() && old.last() == new.last() {
            old.pop();
            new.pop();
        }
        for (nodes, add) in [(old, false), (new, true)] {
            for id in nodes {
                let before = self.focus_within.get(id).copied().unwrap_or_default();
                let after = if add {
                    FocusWithin {
                        focused: before.focused + count.focused,
                        visible: before.visible + count.visible,
                    }
                } else {
                    FocusWithin {
                        focused: before.focused - count.focused,
                        visible: before.visible - count.visible,
                    }
                };
                if after == FocusWithin::default() {
                    self.focus_within.remove(id);
                } else {
                    self.focus_within.insert(id, after);
                }
                let mut state = self.pseudo_state(id);
                state.set(P::FOCUS_WITHIN, after.focused > 0);
                state.set(P::FOCUS_VISIBLE_WITHIN, after.visible > 0);
                self.write_pseudo(id, state);
            }
        }
    }
}
