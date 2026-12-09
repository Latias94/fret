//! One host producer and one UI consumer per session.

use std::{
    cell::UnsafeCell,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use fret_core::{OccupantId, Transform2d, UiTree};

use crate::abi::*;

pub const FRET_TELEMETRY_LANES: usize = 8;
pub const FRET_TELEMETRY_CAPACITY: usize = 64;
const DEADZONE: f32 = 0.05;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FretTelemetryBuffer {
    pub translation: [[f32; 2]; FRET_TELEMETRY_LANES],
}

#[repr(align(64))]
struct CacheLine<T>(T);

/// Opaque shared borrow from a live session. Producer indices and the consumer index
/// occupy separate cache lines. No Rust reference to a slot outlives its ownership.
pub struct FretTelemetryIngress {
    head: CacheLine<AtomicUsize>,
    tail: CacheLine<AtomicUsize>,
    reserved: AtomicBool,
    slots: CacheLine<[UnsafeCell<FretTelemetryBuffer>; FRET_TELEMETRY_CAPACITY]>,
}

// SAFETY: Release/acquire on head and tail transfers slots between the two endpoints.
// The producer ABI is unsafe and permits just one writer and one outstanding reservation.
unsafe impl Sync for FretTelemetryIngress {}

impl Default for FretTelemetryIngress {
    fn default() -> Self {
        Self {
            head: CacheLine(AtomicUsize::new(0)),
            tail: CacheLine(AtomicUsize::new(0)),
            reserved: AtomicBool::new(false),
            slots: CacheLine(std::array::from_fn(|_| UnsafeCell::default())),
        }
    }
}

impl FretTelemetryIngress {
    fn reserve(&self) -> FretResult<*mut FretTelemetryBuffer> {
        if self.reserved.load(Ordering::Relaxed) {
            return Err(FRET_ERR_BUSY);
        }
        let head = self.head.0.load(Ordering::Relaxed);
        let tail = self.tail.0.load(Ordering::Acquire);
        if head.wrapping_sub(tail) == FRET_TELEMETRY_CAPACITY {
            return Err(FRET_ERR_CAPACITY);
        }
        self.reserved.store(true, Ordering::Relaxed);
        Ok(self.slots.0[head % FRET_TELEMETRY_CAPACITY].get())
    }

    fn finish(&self, publish: bool) -> FretResult<()> {
        if !self.reserved.swap(false, Ordering::Relaxed) {
            return Err(FRET_ERR_INVALID_ARGUMENT);
        }
        if publish {
            let head = self.head.0.load(Ordering::Relaxed);
            self.head.0.store(head.wrapping_add(1), Ordering::Release);
        }
        Ok(())
    }

    pub(crate) fn consume_latest(
        &self,
        use_sample: impl FnOnce(&FretTelemetryBuffer) -> u32,
    ) -> u32 {
        let tail = self.tail.0.load(Ordering::Relaxed);
        let head = self.head.0.load(Ordering::Acquire);
        if tail == head {
            return 0;
        }
        let index = head.wrapping_sub(1) % FRET_TELEMETRY_CAPACITY;
        // SAFETY: This slot was published by the writer and remains occupied until tail advances.
        let changed = use_sample(unsafe { &*self.slots.0[index].get() });
        self.tail.0.store(head, Ordering::Release);
        changed
    }
}

/// Requests a writable, cache-line-aligned payload slot. Initialize all lanes before publishing.
///
/// # Safety
/// `ingress` must be a live borrow for the entire reservation. Only the designated producer may
/// call this function, and it must provide an exclusive writable output slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fret_telemetry_begin_write(
    ingress: *const FretTelemetryIngress,
    out: *mut *mut FretTelemetryBuffer,
) -> FretStatus {
    let result = (|| {
        checked_ptr(ingress)?;
        checked_ptr(out)?;
        // SAFETY: The producer owns out and its live shared borrow of ingress.
        unsafe { out.write((*ingress).reserve()?) };
        Ok(())
    })();
    result.err().unwrap_or(FRET_OK)
}

/// Publishes the most recent reservation and ends the producer's borrow of the slot.
///
/// # Safety
/// The designated producer must still hold the matching reservation on a live ingress.
/// It must have initialized all lanes and must stop accessing the slot before calling this.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fret_telemetry_publish(
    ingress: *const FretTelemetryIngress,
) -> FretStatus {
    // SAFETY: The ABI caller owns a matching producer reservation and lifetime.
    unsafe { finish(ingress, true) }
}

/// Releases the reservation without publishing a sample.
///
/// # Safety
/// The designated producer must still hold the matching reservation on a live ingress.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fret_telemetry_discard(
    ingress: *const FretTelemetryIngress,
) -> FretStatus {
    // SAFETY: The ABI caller owns a matching producer reservation and lifetime.
    unsafe { finish(ingress, false) }
}

unsafe fn finish(ingress: *const FretTelemetryIngress, publish: bool) -> FretStatus {
    let result = (|| {
        checked_ptr(ingress)?;
        // SAFETY: The producer holds a valid, shared ingress borrow.
        unsafe { (*ingress).finish(publish) }
    })();
    result.err().unwrap_or(FRET_OK)
}

#[derive(Clone, Copy)]
struct Binding {
    occupant: OccupantId,
    applied: [f32; 2],
    needs_sample: bool,
}

#[derive(Default)]
pub(crate) struct TelemetryBindings {
    last: [[u32; 2]; FRET_TELEMETRY_LANES],
    bindings: [Option<Binding>; FRET_TELEMETRY_LANES],
    refresh: bool,
}

impl TelemetryBindings {
    pub(crate) fn bind(&mut self, tree: &UiTree, lane: u32, target: OccupantId) -> FretResult<()> {
        let index = lane as usize;
        let slot = self.bindings.get(index).ok_or(FRET_ERR_INVALID_ARGUMENT)?;
        if slot.is_some_and(|binding| binding.occupant == target) {
            return Ok(());
        }
        // One owner per node avoids two lanes fighting over its transform.
        if self
            .bindings
            .iter()
            .flatten()
            .any(|binding| binding.occupant == target)
        {
            return Err(FRET_ERR_BUSY);
        }
        self.bindings[index] = Some(Binding {
            occupant: target,
            applied: tree.transform(target.node).unwrap_or_default().translate,
            needs_sample: true,
        });
        self.refresh = true;
        Ok(())
    }

    pub(crate) fn apply(&mut self, tree: &mut UiTree, sample: &FretTelemetryBuffer) -> u32 {
        let words = sample.translation.map(|pair| pair.map(f32::to_bits));
        // A full line of bitwise-comparable words makes a settled sample one fixed-width compare.
        if self.last == words && !self.refresh {
            return 0;
        }
        self.refresh = false;
        let mut changed = 0;
        for (index, slot) in self.bindings.iter_mut().enumerate() {
            let Some(binding) = slot else { continue };
            if words[index] == self.last[index] && !binding.needs_sample {
                continue;
            }
            binding.needs_sample = false;
            if !binding.occupant.is_live_in(tree) {
                *slot = None;
                continue;
            }
            let next = sample.translation[index];
            let dx = next[0] - binding.applied[0];
            let dy = next[1] - binding.applied[1];
            if !next.into_iter().all(f32::is_finite) || dx * dx + dy * dy < DEADZONE * DEADZONE {
                continue;
            }
            let id = binding.occupant.node;
            let mut transform: Transform2d = tree.transform(id).unwrap_or_default();
            transform.translate = next;
            // The public geometry path invalidates both paint and hit geometry.
            if let Ok(updated) = tree
                .node_mut(id)
                .and_then(|mut node| node.set_transform(transform))
            {
                binding.applied = next;
                changed |= u32::from(updated) << index;
            }
        }
        self.last = words;
        changed
    }
}
