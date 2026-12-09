use std::time::Duration;

use fret_core::{
    NodeId, OccupantId, PointerId, SeatId, SeatStamp, UiTree,
    input::{InputDeviceId, SafeCorridor},
};
use smallvec::SmallVec;

type PointerContact = (InputDeviceId, PointerId);

/// Safe-triangle corridor paired with its monotonic sample timestamp for unified hover grace.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(crate) struct TimedCorridor {
    geometry: SafeCorridor,
    sampled_at: Duration,
}

#[allow(dead_code)]
impl TimedCorridor {
    pub(crate) fn new(geometry: SafeCorridor, sampled_at: Duration) -> Self {
        Self {
            geometry,
            sampled_at,
        }
    }

    pub(crate) fn geometry(self) -> SafeCorridor {
        self.geometry
    }

    pub(crate) fn geometry_mut(&mut self) -> &mut SafeCorridor {
        &mut self.geometry
    }

    pub(crate) fn sample(&mut self, now: Duration) -> bool {
        self.geometry
            .tick(now.saturating_sub(self.sampled_at).as_secs_f32());
        self.sampled_at = now;
        self.geometry.is_active()
    }

    pub(crate) fn deadline(self) -> Duration {
        self.sampled_at
            .saturating_add(Duration::from_secs_f32(self.geometry.remaining_seconds()))
    }

    pub(crate) fn rebase(&mut self, previous: Duration, now: Duration) {
        let _ = self.sample(previous);
        self.sampled_at = now;
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct HoverEntry<T> {
    pub(crate) contact: PointerContact,
    pub(crate) surface: OccupantId,
    pub(crate) seat: SeatStamp,
    pub(crate) metadata: T,
}

impl<T> HoverEntry<T> {
    pub(crate) fn is_eligible_in(&self, tree: &UiTree) -> bool {
        let (device, pointer) = self.contact;
        self.surface.is_live_in(tree)
            && tree.window_has_focus(self.surface.node)
            && tree.pointer_device_seat(device) == self.seat.seat
            && tree.is_seat_stamp_live(self.seat)
            && tree.pointer_hover_eligible_for_device(device, pointer)
    }

    pub(crate) fn live_position(&self, tree: &UiTree) -> Option<[f32; 2]> {
        let (device, pointer) = self.contact;
        self.is_eligible_in(tree)
            .then(|| tree.pointer_position_in_for_device(self.surface.node, device, pointer))?
    }
}

/// Tracks one sample per physical contact, with inline space for two concurrent pointers.
#[derive(Debug, Default, Clone)]
pub(crate) struct HoverTracker<T = ()> {
    entries: SmallVec<[HoverEntry<T>; 2]>,
}

#[allow(dead_code)]
impl<T> HoverTracker<T> {
    pub(crate) fn insert(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        contact: PointerContact,
        metadata: T,
    ) -> bool {
        let Some(surface) = tree.occupant_id(surface) else {
            return self.remove(contact);
        };
        let entry = HoverEntry {
            surface,
            contact,
            seat: tree.seat_stamp(tree.pointer_device_seat(contact.0)),
            metadata,
        };
        if entry.live_position(tree).is_none() {
            return self.remove(contact);
        }
        if let Some(previous) = self
            .entries
            .iter_mut()
            .find(|entry| entry.contact == contact)
        {
            let changed = previous.surface != entry.surface || previous.seat != entry.seat;
            *previous = entry;
            changed
        } else {
            self.entries.push(entry);
            true
        }
    }

    /// Inserts or refreshes a contact entry without requiring `live_position` (for leave/corridor states).
    pub(crate) fn upsert_entry(
        &mut self,
        tree: &UiTree,
        surface: NodeId,
        contact: PointerContact,
        create: impl FnOnce() -> T,
    ) -> Option<&mut HoverEntry<T>> {
        let surface = tree.occupant_id(surface)?;
        let seat = tree.seat_stamp(tree.pointer_device_seat(contact.0));
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.contact == contact)
        {
            let entry = &mut self.entries[index];
            entry.surface = surface;
            entry.seat = seat;
            return Some(entry);
        }
        self.entries.push(HoverEntry {
            contact,
            surface,
            seat,
            metadata: create(),
        });
        self.entries.last_mut()
    }

    pub(crate) fn get(&self, contact: PointerContact) -> Option<&HoverEntry<T>> {
        self.entries.iter().find(|entry| entry.contact == contact)
    }

    pub(crate) fn get_mut(&mut self, contact: PointerContact) -> Option<&mut HoverEntry<T>> {
        self.entries
            .iter_mut()
            .find(|entry| entry.contact == contact)
    }

    pub(crate) fn remove(&mut self, contact: PointerContact) -> bool {
        self.retain(|entry| entry.contact != contact)
    }

    pub(crate) fn clear_surface(&mut self, surface: NodeId) -> bool {
        self.retain(|entry| entry.surface.node != surface)
    }

    pub(crate) fn clear_seat(&mut self, seat: SeatId) -> bool {
        self.retain(|entry| entry.seat.seat != seat)
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(crate) fn retain_live(
        &mut self,
        tree: &UiTree,
        mut accepts: impl FnMut(&HoverEntry<T>, [f32; 2]) -> bool,
    ) -> bool {
        self.retain(|entry| {
            entry
                .live_position(tree)
                .is_some_and(|point| accepts(entry, point))
        })
    }

    pub(crate) fn retain_live_mut(
        &mut self,
        tree: &UiTree,
        mut accepts: impl FnMut(&mut HoverEntry<T>, [f32; 2]) -> bool,
    ) -> bool {
        self.retain_mut(|entry| {
            entry
                .live_position(tree)
                .is_some_and(|point| accepts(entry, point))
        })
    }

    pub(crate) fn retain_mut(
        &mut self,
        mut accepts: impl FnMut(&mut HoverEntry<T>) -> bool,
    ) -> bool {
        let previous = self.entries.len();
        self.entries.retain_mut(|entry| accepts(entry));
        self.entries.len() != previous
    }

    fn retain(&mut self, mut accepts: impl FnMut(&HoverEntry<T>) -> bool) -> bool {
        let previous = self.entries.len();
        self.entries.retain(|entry| accepts(entry));
        self.entries.len() != previous
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn is_hovered(&self) -> bool {
        !self.is_empty()
    }

    pub(crate) fn contains(&self, contact: PointerContact) -> bool {
        self.iter().any(|entry| entry.contact == contact)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &HoverEntry<T>> {
        self.entries.iter()
    }

    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut HoverEntry<T>> {
        self.entries.iter_mut()
    }
}
