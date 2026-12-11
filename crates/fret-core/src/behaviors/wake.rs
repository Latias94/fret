//! Sparse scheduling leases for the retained presentations of one tree.

use std::{
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak},
    time::Duration,
};

use rustc_hash::FxHashMap;
use slotmap::{Key, SlotMap, new_key_type};
use smallvec::SmallVec;

use crate::{NodeId, OccupantId, TreeId, UiTree, WakeDemand};

/// A clock snapshot usable while mutating independent input state. Presenters can
/// supply an absolute host sample or advance elapsed motion time directly.
#[derive(Debug, Clone, Copy)]
pub(crate) struct InputClock {
    elapsed: u64,
    host: Option<u64>,
}

impl InputClock {
    pub(crate) fn now(self) -> u64 {
        self.host.unwrap_or(self.elapsed)
    }

    pub(crate) fn with_elapsed_floor(mut self, elapsed: u64) -> Self {
        self.elapsed = self.elapsed.max(elapsed);
        self
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct OneShotDeadline {
    due: u64,
    host_time: bool,
}

impl OneShotDeadline {
    pub(crate) fn after(clock: InputClock, delay: Duration) -> Self {
        let ns = u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX);
        Self {
            due: clock.now().saturating_add(ns),
            host_time: clock.host.is_some(),
        }
    }

    pub(crate) fn remaining(self, clock: InputClock) -> u64 {
        let now = if self.host_time {
            clock.now()
        } else {
            clock.elapsed
        };
        self.due.saturating_sub(now)
    }

    pub(crate) fn is_due(self, clock: InputClock) -> bool {
        self.remaining(clock) == 0
    }

    pub(crate) fn deadline_ns(self, clock: InputClock, now: u64) -> u64 {
        if self.host_time {
            self.due
        } else {
            now.saturating_add(self.remaining(clock))
        }
    }
}

impl UiTree {
    pub(crate) fn input_clock(&self) -> InputClock {
        InputClock {
            elapsed: u64::try_from(self.motion_time().as_nanos()).unwrap_or(u64::MAX),
            host: self.frame_monotonic_ns,
        }
    }
}

new_key_type! { struct WakeSlot; }

/// A generational key scoped to its issuing tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WakeLeaseId(TreeId, WakeSlot);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
/// Category of retained work that may require a frame or timer deadline.
pub enum WakeReason {
    /// Keyframe playback.
    Animation,
    /// Property transition toward a new authored value.
    Transition,
    /// Motion bringing a retained node into presentation.
    Entrance,
    /// Motion preserving a retired node for its exit presentation.
    Exit,
    /// Layout transition sampled as a visual transform.
    Flip,
    /// Inertial or programmatic scrolling.
    Scroll,
    /// Timer for a transient notification.
    Toast,
    /// Tooltip delay or related tooltip scheduling.
    Tooltip,
    /// Deadline for submenu hover containment.
    SafeCorridor,
    /// Deferred activation of a drag hover target.
    SpringLoad,
    /// Repeating directional navigation from a gamepad.
    GamepadRepeat,
    /// Scheduled text caret visibility change.
    Caret,
    /// Deadline for a partially matched shortcut chord.
    ShortcutChord,
    /// Pending pointer cleanup or route update.
    PointerWork,
    /// Clocked glyph motion or coloring.
    TextEffect,
    /// Autoscroll for a text selection extending past its viewport.
    TextSelectionScroll,
    /// Explicit paint frame requested by the caller.
    ExternalFrameRequest,
    /// Deferred cleanup of a revoked pointer transfer.
    TransferRevocation,
    /// Work scheduled by a mounted controller.
    Controller,
    /// Caller-defined reason reported under a stable static name.
    Custom(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Retained scheduling demand attributed to one surface and optional occupant.
pub struct WakeLease {
    /// Presenting root whose host schedule receives this demand.
    pub surface_root: NodeId,
    /// Optional occupant whose retirement revokes this lease.
    pub owner: Option<OccupantId>,
    /// Producer category exposed to scheduling diagnostics.
    pub reason: WakeReason,
    /// Requested frame cadence or deadline.
    pub demand: WakeDemand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Copy of a live wake registration for inspection.
pub struct WakeLeaseSnapshot {
    /// Generational ID of the registration in its owning tree.
    pub id: WakeLeaseId,
    /// Scheduling payload effective at the time of observation.
    pub lease: WakeLease,
}

#[derive(Debug)]
struct Entry {
    lease: WakeLease,
    scoped: bool,
    elapsed_sample: Option<Duration>,
}

impl Entry {
    fn is_live(&self, tree: &UiTree) -> bool {
        self.lease.owner.is_none_or(|owner| {
            owner.is_live_in(tree)
                && (!self.scoped
                    || tree.interaction_mount_live(owner.node)
                        && tree.is_presented_on(self.lease.surface_root, owner.node))
        })
    }

    fn demand(&self, tree: &UiTree, monotonic_ns: u64) -> WakeDemand {
        if self.scoped
            && self.lease.reason == WakeReason::Animation
            && self
                .lease
                .owner
                .is_some_and(|owner| !tree.is_painted(owner.node))
        {
            return WakeDemand::Parked;
        }
        let demand = self.lease.demand;
        if let (Some(sample), Some(deadline_ns)) = (self.elapsed_sample, demand.deadline_ns()) {
            let input = Duration::try_from_secs_f64(tree.input_time()).unwrap_or(Duration::MAX);
            let remaining = Duration::from_nanos(deadline_ns).saturating_sub(sample.max(input));
            WakeDemand::OneShotDeadline {
                deadline_ns: monotonic_ns.saturating_add(remaining.as_nanos() as u64),
            }
        } else {
            demand
        }
    }
}

type SlotsByNode = FxHashMap<NodeId, SmallVec<[WakeSlot; 2]>>;

#[derive(Debug, Default)]
struct Leases {
    entries: SlotMap<WakeSlot, Entry>,
    by_surface: SlotsByNode,
    by_owner: SlotsByNode,
}

impl Leases {
    fn insert(&mut self, entry: Entry) -> WakeSlot {
        let WakeLease {
            surface_root,
            owner,
            ..
        } = entry.lease;
        let slot = self.entries.insert(entry);
        self.by_surface.entry(surface_root).or_default().push(slot);
        if let Some(owner) = owner {
            self.by_owner.entry(owner.node).or_default().push(slot);
        }
        slot
    }

    fn unlink(index: &mut SlotsByNode, node: NodeId, slot: WakeSlot) {
        if let std::collections::hash_map::Entry::Occupied(mut entry) = index.entry(node) {
            let slots = entry.get_mut();
            if let Some(position) = slots.iter().position(|&item| item == slot) {
                slots.swap_remove(position);
            }
            if slots.is_empty() {
                entry.remove();
            }
        }
    }

    fn remove(&mut self, slot: WakeSlot) -> bool {
        let Some(entry) = self.entries.remove(slot) else {
            return false;
        };
        Self::unlink(&mut self.by_surface, entry.lease.surface_root, slot);
        if let Some(owner) = entry.lease.owner {
            Self::unlink(&mut self.by_owner, owner.node, slot);
        }
        true
    }

    fn surface(&self, root: NodeId) -> impl Iterator<Item = (WakeSlot, &Entry)> {
        self.by_surface
            .get(&root)
            .into_iter()
            .flatten()
            .map(|&slot| (slot, &self.entries[slot]))
    }
}

fn lock(leases: &Mutex<Leases>) -> MutexGuard<'_, Leases> {
    leases.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The retained wake leases of a tree, allocated on the first registration.
#[derive(Debug, Default)]
pub struct WakeRegistry(OnceLock<Arc<Mutex<Leases>>>);

impl WakeRegistry {
    fn leases(&self) -> Option<MutexGuard<'_, Leases>> {
        self.0.get().map(|leases| lock(leases))
    }

    fn register(&self, entry: Entry) -> (WakeSlot, &Arc<Mutex<Leases>>) {
        let leases = self.0.get_or_init(Arc::default);
        (lock(leases).insert(entry), leases)
    }

    pub(crate) fn retire_owner(&self, node: NodeId) {
        if let Some(mut leases) = self.leases()
            && let Some(slots) = leases.by_owner.remove(&node)
        {
            for slot in slots {
                leases.remove(slot);
            }
        }
    }

    pub(crate) fn retire_surface(&self, node: NodeId) {
        if let Some(mut leases) = self.leases()
            && let Some(slots) = leases.by_surface.remove(&node)
        {
            for slot in slots {
                leases.remove(slot);
            }
        }
    }
}

/// A wake registration released when its controller drops the timer slot.
#[doc(hidden)]
#[derive(Debug)]
pub struct ScopedWakeLease {
    id: WakeLeaseId,
    registry: Weak<Mutex<Leases>>,
}

impl ScopedWakeLease {
    /// Updates the deadline and, for elapsed-only timers, the latest caller clock sample.
    pub fn update(&self, demand: WakeDemand, elapsed_sample: Option<Duration>) -> bool {
        let Some(registry) = self.registry.upgrade() else {
            return false;
        };
        let mut leases = lock(&registry);
        let Some(entry) = leases.entries.get_mut(self.id.1) else {
            return false;
        };
        entry.lease.demand = demand;
        entry.elapsed_sample = elapsed_sample;
        true
    }

    pub fn demand(&self, tree: &UiTree, surface: NodeId, monotonic_ns: u64) -> WakeDemand {
        if self.id.0 == tree.id()
            && let Some(leases) = tree.wake_registry.leases()
            && let Some(entry) = leases.entries.get(self.id.1)
            && entry.lease.surface_root == surface
            && entry.is_live(tree)
        {
            entry.demand(tree, monotonic_ns)
        } else {
            WakeDemand::Parked
        }
    }
}

impl Drop for ScopedWakeLease {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            lock(&registry).remove(self.id.1);
        }
    }
}

impl UiTree {
    /// Registers wake work on one surface. Missing roots and stale owners return an invalid ID.
    pub fn acquire_wake_lease(
        &mut self,
        surface_root: NodeId,
        owner: Option<OccupantId>,
        reason: WakeReason,
        demand: WakeDemand,
    ) -> WakeLeaseId {
        let slot = if self.kind(surface_root).is_some()
            && owner.is_none_or(|owner| owner.is_live_in(self))
        {
            self.wake_registry
                .register(Entry {
                    lease: WakeLease {
                        surface_root,
                        owner,
                        reason,
                        demand,
                    },
                    scoped: false,
                    elapsed_sample: None,
                })
                .0
        } else {
            WakeSlot::null()
        };
        WakeLeaseId(self.id(), slot)
    }

    /// Replaces a registered demand. Returns `false` for a foreign or stale lease ID.
    pub fn update_wake_lease(&mut self, lease: WakeLeaseId, demand: WakeDemand) -> bool {
        if lease.0 == self.id()
            && let Some(mut leases) = self.wake_registry.leases()
            && let Some(entry) = leases.entries.get_mut(lease.1)
        {
            entry.lease.demand = demand;
            entry.elapsed_sample = None;
            true
        } else {
            false
        }
    }

    /// Removes a wake registration. Returns whether it was present in this tree.
    pub fn release_wake_lease(&mut self, lease: WakeLeaseId) -> bool {
        lease.0 == self.id()
            && self
                .wake_registry
                .leases()
                .is_some_and(|mut leases| leases.remove(lease.1))
    }

    /// Copies a surface's live registrations for inspection without retaining a registry lock.
    /// An elapsed-only controller's snapshot uses its elapsed deadline until a host clock is supplied.
    pub fn wake_leases(
        &self,
        surface_root: NodeId,
    ) -> impl Iterator<Item = WakeLeaseSnapshot> + '_ {
        self.wake_lease_snapshots(surface_root, None)
    }

    pub(crate) fn wake_leases_at(
        &self,
        surface_root: NodeId,
        monotonic_ns: u64,
    ) -> impl Iterator<Item = WakeLeaseSnapshot> + '_ {
        self.wake_lease_snapshots(surface_root, Some(monotonic_ns))
    }

    fn wake_lease_snapshots(
        &self,
        surface_root: NodeId,
        monotonic_ns: Option<u64>,
    ) -> impl Iterator<Item = WakeLeaseSnapshot> + '_ {
        let mut snapshots = SmallVec::<[_; 4]>::new();
        if let Some(leases) = self.wake_registry.leases() {
            snapshots.extend(leases.surface(surface_root).filter_map(|(slot, entry)| {
                entry.is_live(self).then_some(WakeLeaseSnapshot {
                    id: WakeLeaseId(self.id(), slot),
                    lease: WakeLease {
                        demand: monotonic_ns
                            .map_or(entry.lease.demand, |now| entry.demand(self, now)),
                        ..entry.lease
                    },
                })
            }));
        }
        snapshots.into_iter()
    }

    pub(crate) fn registered_wake_demand(&self, root: NodeId, monotonic_ns: u64) -> WakeDemand {
        self.wake_registry
            .leases()
            .map_or(WakeDemand::Parked, |leases| {
                let mut demand = WakeDemand::Parked;
                for (_, entry) in leases
                    .surface(root)
                    .filter(|(_, entry)| entry.is_live(self))
                {
                    demand = demand.combine(entry.demand(self, monotonic_ns));
                    if demand == WakeDemand::ContinuousFrame {
                        break;
                    }
                }
                demand
            })
    }

    /// Registers an occupant's wake for the lifetime of the returned handle.
    #[doc(hidden)]
    pub fn register_scoped_wake(
        &self,
        surface_root: NodeId,
        owner: OccupantId,
        reason: WakeReason,
        demand: WakeDemand,
        elapsed_sample: Option<Duration>,
    ) -> Option<ScopedWakeLease> {
        if self.kind(surface_root).is_none() || !owner.is_live_in(self) {
            return None;
        }
        let (slot, registry) = self.wake_registry.register(Entry {
            lease: WakeLease {
                surface_root,
                owner: Some(owner),
                reason,
                demand,
            },
            scoped: true,
            elapsed_sample,
        });
        Some(ScopedWakeLease {
            id: WakeLeaseId(self.id(), slot),
            registry: Arc::downgrade(registry),
        })
    }
}
