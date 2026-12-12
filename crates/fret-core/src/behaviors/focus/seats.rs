use std::collections::BTreeMap;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::{ActiveInputDevice, NodeId, OccupantId, SeatId, UiTree};

use super::{FocusCause, navigation::NavManifold};

/// Input prompt family for a navigation seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ControllerGlyphFamily {
    /// Keyboard and mouse prompts.
    #[default]
    Kbm,
    /// Xbox-style controller prompts.
    Xbox,
    /// PlayStation-style controller prompts.
    PlayStation,
    /// Nintendo-style controller prompts.
    Nintendo,
    /// Steam Deck controller prompts.
    SteamDeck,
    /// Touch interaction prompts.
    Touch,
}

impl ControllerGlyphFamily {
    /// Returns the lowercase identifier used in prompt metadata.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kbm => "kbm",
            Self::Xbox => "xbox",
            Self::PlayStation => "playstation",
            Self::Nintendo => "nintendo",
            Self::SteamDeck => "steamdeck",
            Self::Touch => "touch",
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct SeatFocus {
    pub target: Option<NodeId>,
    pub surface: Option<NodeId>,
    pub cause: FocusCause,
    pub revision: u64,
    pub intent_revision: u64,
    pub visible: bool,
    pub engaged: bool,
    pub device: ActiveInputDevice,
    gamepad_glyphs: Option<ControllerGlyphFamily>,
    pub manifold: Option<NavManifold>,
    pub history: SmallVec<[OccupantId; 8]>,
    pub remembered: FxHashMap<NodeId, OccupantId>,
}

#[derive(Debug, Default)]
pub(super) struct FocusSeats {
    pub primary: SeatFocus,
    additional: BTreeMap<SeatId, SeatFocus>,
}

impl FocusSeats {
    pub fn get(&self, seat: SeatId) -> Option<&SeatFocus> {
        if seat == SeatId::PRIMARY {
            Some(&self.primary)
        } else {
            self.additional.get(&seat)
        }
    }

    pub fn get_mut(&mut self, seat: SeatId) -> &mut SeatFocus {
        if seat == SeatId::PRIMARY {
            &mut self.primary
        } else {
            self.additional.entry(seat).or_default()
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (SeatId, &SeatFocus)> {
        std::iter::once((SeatId::PRIMARY, &self.primary))
            .chain(self.additional.iter().map(|(&seat, focus)| (seat, focus)))
    }

    pub fn next_focused(&self, after: Option<SeatId>) -> Option<(SeatId, NodeId)> {
        use std::ops::Bound::{Excluded, Unbounded};

        if after.is_none()
            && let Some(target) = self.primary.target
        {
            return Some((SeatId::PRIMARY, target));
        }
        self.additional
            .range((after.map_or(Unbounded, Excluded), Unbounded))
            .find_map(|(&seat, focus)| Some((seat, focus.target?)))
    }

    pub fn retire_occupant(&mut self, id: NodeId) {
        for focus in std::iter::once(&mut self.primary).chain(self.additional.values_mut()) {
            focus.history.retain(|old| old.node != id);
            focus
                .remembered
                .retain(|scope, occupant| *scope != id && occupant.node != id);
            if focus.target == Some(id) {
                focus.revision = focus.revision.wrapping_add(1);
                focus.target = None;
                focus.visible = false;
                focus.engaged = false;
                focus.manifold = None;
            }
            if focus.manifold.is_some_and(|manifold| manifold.scope == id) {
                focus.manifold = None;
            }
        }
    }

    pub fn remove_surface(&mut self, id: NodeId) {
        for focus in std::iter::once(&mut self.primary).chain(self.additional.values_mut()) {
            if focus.surface == Some(id) {
                focus.surface = None;
                focus.manifold = None;
            }
        }
    }

    pub fn forget_scope(&mut self, scope: NodeId) {
        for focus in self.additional.values_mut() {
            focus.remembered.remove(&scope);
        }
    }
}

impl UiTree {
    /// The prompt family for the active device of this seat.
    pub fn controller_glyph_family_for_seat(&self, seat: SeatId) -> ControllerGlyphFamily {
        let Some(focus) = self.focus.seats.get(seat) else {
            return ControllerGlyphFamily::Kbm;
        };
        match focus.device {
            ActiveInputDevice::Gamepad => {
                focus.gamepad_glyphs.unwrap_or(ControllerGlyphFamily::Xbox)
            }
            ActiveInputDevice::Touch => ControllerGlyphFamily::Touch,
            _ => ControllerGlyphFamily::Kbm,
        }
    }

    /// Supplies gamepad prompt metadata. The seat's input modality follows its input events.
    pub fn set_controller_glyph_family_for_seat(
        &mut self,
        seat: SeatId,
        family: ControllerGlyphFamily,
    ) {
        self.focus.seats.get_mut(seat).gamepad_glyphs = Some(family);
    }

    /// Reports whether a focused gamepad control is engaged for this seat.
    pub fn gamepad_engaged_for_seat(&self, seat: SeatId) -> bool {
        self.focus
            .seats
            .get(seat)
            .is_some_and(|focus| focus.engaged)
    }

    /// Changes engagement on the seat's currently focused gamepad target.
    /// Engagement ends on focus or input device changes.
    pub fn set_gamepad_engaged_for_seat(&mut self, seat: SeatId, engaged: bool) {
        let Some(focus) = self.focus.seats.get(seat) else {
            return;
        };
        if let Some(id) = focus.target
            && focus.device == ActiveInputDevice::Gamepad
            && focus.engaged != engaged
        {
            self.focus.seats.get_mut(seat).engaged = engaged;
            self.with_cue_origin((self.cue_origin().0, seat), |tree| {
                tree.refresh_focus_pseudo(id);
            });
        }
    }

    /// Retires a disconnected controller's seat, focus history, and prompt metadata.
    pub fn disconnect_gamepad_seat(&mut self, seat: SeatId) {
        self.retire_input_seat(seat);
    }

    pub(crate) fn retire_focus_seat(&mut self, seat: SeatId) {
        self.focus
            .continuations
            .retain(|&(_, owner), _| owner != seat);
        self.clear_focus_for_seat(seat);
        self.focus.restores.retain(|request| request.seat != seat);
        for cursors in self.focus.logical_cursors.values_mut() {
            cursors.seats.retain(|(owner, _)| *owner != seat);
        }
        if seat == SeatId::PRIMARY {
            for rules in self.focus.rules.values_mut() {
                rules.remembered = None;
                if let Some(scope) = &mut rules.scope {
                    scope.last_focused = None;
                }
            }
            let focus = &mut self.focus.seats.primary;
            let revision = focus.revision.wrapping_add(1);
            let intent_revision = focus.intent_revision.wrapping_add(1);
            *focus = SeatFocus {
                revision,
                intent_revision,
                ..Default::default()
            };
        } else {
            self.focus.seats.additional.remove(&seat);
        }
    }
}

#[cfg(test)]
mod tests {
    use slotmap::SlotMap;

    use super::*;

    #[test]
    fn removing_a_stale_focus_target_does_not_lose_the_seat_surface() {
        let mut nodes = SlotMap::<NodeId, ()>::with_key();
        let surface = nodes.insert(());
        let target = nodes.insert(());
        let mut seats = FocusSeats::default();
        let seat = seats.get_mut(SeatId(1));
        seat.surface = Some(surface);
        seat.target = Some(target);

        seats.retire_occupant(target);

        let seat = seats.get(SeatId(1)).unwrap();
        assert_eq!(seat.target, None);
        assert_eq!(seat.surface, Some(surface));
    }
}
