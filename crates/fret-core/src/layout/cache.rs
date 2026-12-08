use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use taffy::tree::{Baselines, CollapsibleMarginSet, ScrollableOverflow};
use taffy::{AvailableSpace, LayoutInput, LayoutOutput, RequestedAxis, RunMode, Size};

pub(super) const NO_SLOT: u32 = u32::MAX;
const CACHE_SLOTS: usize = 9;

#[derive(Debug)]
enum Slot<T> {
    Used(T),
    Free(u32),
}

/// Indices belong to the retained node or to the arena that manages their references.
#[derive(Debug)]
pub(super) struct Pool<T> {
    slots: Vec<Slot<T>>,
    free: u32,
}

impl<T> Default for Pool<T> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            free: NO_SLOT,
        }
    }
}

impl<T> Pool<T> {
    pub(super) fn insert(&mut self, value: T) -> u32 {
        if self.free == NO_SLOT {
            let id = u32::try_from(self.slots.len()).expect("layout pool index");
            assert!(id < 1 << 31, "layout pool exhausted");
            self.slots.push(Slot::Used(value));
            id
        } else {
            let id = self.free;
            let slot = &mut self.slots[id as usize];
            let Slot::Free(next) = std::mem::replace(slot, Slot::Used(value)) else {
                unreachable!("layout pool free list");
            };
            self.free = next;
            id
        }
    }

    pub(super) fn get(&self, id: u32) -> Option<&T> {
        match self.slots.get(id as usize)? {
            Slot::Used(value) => Some(value),
            Slot::Free(_) => None,
        }
    }

    pub(super) fn get_mut(&mut self, id: u32) -> &mut T {
        match &mut self.slots[id as usize] {
            Slot::Used(value) => value,
            Slot::Free(_) => unreachable!("live layout pool index"),
        }
    }

    pub(super) fn remove(&mut self, id: u32) -> T {
        let slot = &mut self.slots[id as usize];
        let Slot::Used(value) = std::mem::replace(slot, Slot::Free(self.free)) else {
            unreachable!("live layout pool index");
        };
        self.free = id;
        value
    }
}

pub(super) fn normalize_available(mut input: LayoutInput) -> LayoutInput {
    input.available_space = input
        .known_dimensions
        .zip_map(input.available_space, |known, space| {
            known.map_or(space, AvailableSpace::Definite)
        });
    input.known_dimensions_are_definite = input
        .known_dimensions_are_definite
        .zip_map(input.known_dimensions, |definite, known| {
            definite || known.is_none()
        });
    input
}

#[derive(Debug, PartialEq)]
struct CachedOutput {
    size: Size<f32>,
    overflow: ScrollableOverflow,
    baselines: Baselines,
}

impl CachedOutput {
    fn new(input: LayoutInput, output: &LayoutOutput) -> Option<Self> {
        // Nonempty out-of-flow lists belong to the current traversal. Fret's supported
        // formatting contexts have no collapsing margins.
        if !output.oof_candidates.is_empty()
            || output.margins_can_collapse_through
            || output.top_margin != CollapsibleMarginSet::ZERO
            || output.bottom_margin != CollapsibleMarginSet::ZERO
        {
            return None;
        }
        Some(if input.run_mode == RunMode::ComputeSize {
            Self {
                size: output.size,
                overflow: ScrollableOverflow::ZERO,
                baselines: Baselines::NONE,
            }
        } else {
            Self {
                size: output.size,
                overflow: output.scrollable_overflow_rect,
                baselines: output.baselines,
            }
        })
    }

    fn layout(&self) -> LayoutOutput {
        // The node already handled its own positioning area before storing this result.
        LayoutOutput::from_sizes_and_baselines(self.size, self.overflow, self.baselines)
    }
}

#[derive(Debug)]
pub(super) struct LayoutCache {
    input: LayoutInput,
    output: CachedOutput,
    next: u32,
    used: AtomicBool,
    baselines: bool,
}

impl LayoutCache {
    fn is_final(&self) -> bool {
        self.input.run_mode == RunMode::PerformLayout
    }

    fn matches(&self, mut input: LayoutInput, baselines: bool) -> bool {
        if self.is_final() {
            return self.input == input && self.baselines == baselines;
        }
        if self.input.axis == RequestedAxis::Both {
            input.axis = RequestedAxis::Both;
        }
        self.input == input
    }
}

impl Pool<LayoutCache> {
    pub(super) fn clear(&mut self, head: &mut u32) {
        while *head != NO_SLOT {
            *head = self.remove(*head).next;
        }
    }

    pub(super) fn find(
        &self,
        mut head: u32,
        input: LayoutInput,
        baselines: bool,
    ) -> Option<LayoutOutput> {
        while let Some(entry) = self.get(head) {
            if entry.matches(input, baselines) {
                entry.used.store(true, Relaxed);
                return Some(entry.output.layout());
            }
            head = entry.next;
        }
        None
    }

    /// Returns whether a probe was discarded. A dirty leaf can only validate its
    /// ancestors' cached results when it can replay every contributing probe.
    pub(super) fn store(
        &mut self,
        head: &mut u32,
        input: LayoutInput,
        output: &LayoutOutput,
        baselines: bool,
    ) -> bool {
        let Some(output) = CachedOutput::new(input, output) else {
            if input.run_mode == RunMode::PerformLayout {
                self.clear(head);
            }
            return true;
        };
        let mut entry = LayoutCache {
            input,
            output,
            next: NO_SLOT,
            used: AtomicBool::new(true),
            baselines,
        };
        let mut ids = [NO_SLOT; CACHE_SLOTS];
        let (mut id, mut len) = (*head, 0);
        while let Some(previous) = self.get(id) {
            if previous.input == input || previous.is_final() && entry.is_final() {
                let discarded = previous.input != input;
                entry.next = previous.next;
                *self.get_mut(id) = entry;
                return discarded;
            }
            ids[len] = id;
            len += 1;
            id = previous.next;
        }
        if len == 0 {
            *head = self.insert(entry);
            return false;
        }
        let tail = ids[len - 1];
        if len < CACHE_SLOTS {
            let new = self.insert(entry);
            self.get_mut(tail).next = new;
            return false;
        }

        // Walk the clock from the front. A used size probe gets a second chance,
        // and the single final layout is pinned because it owns current child geometry.
        let mut sizes = ids
            .into_iter()
            .enumerate()
            .filter(|&(_, id)| self.get(id).is_some_and(|entry| !entry.is_final()));
        let first = sizes.clone().next().expect("cache has size probes");
        let (index, victim) = sizes
            .find(|&(_, id)| {
                !self
                    .get(id)
                    .expect("live layout cache")
                    .used
                    .swap(false, Relaxed)
            })
            .unwrap_or(first);
        if victim != tail {
            let next = self.get(victim).expect("live layout cache").next;
            if index == 0 {
                *head = next;
            } else {
                self.get_mut(ids[index - 1]).next = next;
            }
            self.get_mut(tail).next = victim;
        }
        *self.get_mut(victim) = entry;
        true
    }

    pub(super) fn measures_as_before(
        &self,
        mut head: u32,
        mut measure: impl FnMut(LayoutInput) -> LayoutOutput,
    ) -> bool {
        let mut final_layout = false;
        while let Some(entry) = self.get(head) {
            let output = measure(entry.input);
            if CachedOutput::new(entry.input, &output).as_ref() != Some(&entry.output) {
                return false;
            }
            final_layout |= entry.is_final();
            head = entry.next;
        }
        final_layout
    }
}
