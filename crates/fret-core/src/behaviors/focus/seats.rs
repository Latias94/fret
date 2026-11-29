use std::collections::BTreeMap;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::{ActiveInputDevice, NodeId, SeatId};

use super::FocusCause;

#[derive(Debug, Default)]
pub(super) struct SeatFocus {
    pub target: Option<NodeId>,
    pub surface: Option<NodeId>,
    pub cause: FocusCause,
    pub visible: bool,
    pub device: ActiveInputDevice,
    pub history: SmallVec<[NodeId; 8]>,
    pub remembered: FxHashMap<NodeId, NodeId>,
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

    pub fn remove_node(&mut self, id: NodeId) {
        for focus in std::iter::once(&mut self.primary).chain(self.additional.values_mut()) {
            focus.history.retain(|old| *old != id);
            focus.remembered.remove(&id);
            if focus.surface == Some(id) {
                focus.surface = None;
            }
        }
    }

    pub fn forget_scope(&mut self, scope: NodeId) {
        for focus in self.additional.values_mut() {
            focus.remembered.remove(&scope);
        }
    }
}
