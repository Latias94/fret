use std::mem;

use fret_render::Rect;
use rustc_hash::{FxHashMap, FxHashSet};
use slotmap::SparseSecondaryMap;

use super::OverscrollBehavior;
use crate::{EventKind, NodeId, PointerId, UiTree, tree::update_sparse};

const DECAY: f32 = 7.5;
const SPRING: f32 = 19.0;
const MAX_OVERSHOOT: f32 = 36.0;
const WHEEL_IDLE_SECONDS: f32 = 0.12;

#[derive(Debug, Clone, Copy)]
struct Rebound {
    start: f32,
    elapsed: f32,
}

impl Rebound {
    fn displacement(self) -> f32 {
        let t = self.elapsed * SPRING;
        self.start * (1.0 + t) * (-t).exp()
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct ScrollTrack {
    velocity: [f32; 2],
    overshoot: [f32; 2],
    rebound: [Option<Rebound>; 2],
    held: bool,
    wheel: Option<WheelHold>,
}

#[derive(Debug, Clone, Copy)]
struct WheelHold {
    owner: (NodeId, PointerId),
    idle_left: Option<f32>,
}

impl ScrollTrack {
    fn release(&mut self, velocity: [f32; 2]) {
        self.held = false;
        self.velocity = std::array::from_fn(|i| {
            if self.overshoot[i] == 0.0 {
                velocity[i]
            } else {
                0.0
            }
        });
        self.rebound = self.overshoot.map(|start| {
            (start != 0.0).then_some(Rebound {
                start,
                elapsed: 0.0,
            })
        });
    }
}

#[derive(Debug, Default)]
pub(crate) struct ScrollMotion {
    tracks: FxHashMap<NodeId, ScrollTrack>,
    resting: FxHashMap<NodeId, ScrollTrack>,
    wheel_targets: SparseSecondaryMap<NodeId, NodeId>,
    phased_wheels: FxHashSet<(NodeId, PointerId)>,
}

impl ScrollMotion {
    pub(crate) fn has_overshoot(&self) -> bool {
        self.tracks
            .values()
            .any(|track| track.overshoot != [0.0; 2])
    }

    pub(crate) fn running(&self) -> bool {
        self.tracks
            .values()
            .any(|track| !track.held || track.wheel.is_some_and(|wheel| wheel.idle_left.is_some()))
    }
}

impl UiTree {
    /// Routes wheel input over a scrollbar part to its sibling scroll viewport.
    pub fn set_wheel_scroll_target(&mut self, part: NodeId, target: Option<NodeId>) {
        let target = target.filter(|&target| self.valid_wheel_target(part, target));
        update_sparse(&mut self.scroll_motion.wheel_targets, part, target);
    }

    pub(crate) fn remove_wheel_scroll_target(&mut self, part: NodeId) {
        self.scroll_motion.wheel_targets.remove(part);
    }

    pub(crate) fn wheel_scroll_target(&self, part: NodeId) -> NodeId {
        self.scroll_motion
            .wheel_targets
            .get(part)
            .copied()
            .filter(|&target| {
                self.valid_wheel_target(part, target)
                    && self.can_interact_in(
                        self.interaction_root(part),
                        target,
                        crate::behaviors::Interaction::Pointer,
                    )
            })
            .unwrap_or(part)
    }

    fn valid_wheel_target(&self, part: NodeId, target: NodeId) -> bool {
        part != target
            && self
                .parent(part)
                .is_some_and(|parent| self.parent(target) == Some(parent))
            && self
                .styles
                .flags
                .get(target)
                .is_some_and(|style| style.scrolls())
    }

    /// Returns the scroll offset at the far edge of each axis, signed from its layout origin.
    pub fn scroll_limit(&self, id: NodeId) -> [f32; 2] {
        self.measured_scroll_limit(id).unwrap_or_default()
    }

    /// Returns the scroll viewport's padding box in node-local layout coordinates.
    pub fn scroll_viewport_rect(&self, id: NodeId) -> Option<Rect> {
        self.styles.flags.get(id).filter(|flags| flags.scrolls())?;
        let bounds = self.local_bounds(id)?;
        let border = self.layout.nodes.get(id)?.measured.border;
        Some(super::inset_rect(
            Rect::new(0.0, 0.0, bounds.width, bounds.height),
            border,
        ))
    }

    fn measured_scroll_limit(&self, id: NodeId) -> Option<[f32; 2]> {
        let axes = self.styles.flags.get(id)?.scroll_axes();
        let limit = self.layout.scroll_limit(id, self.local_bounds(id)?)?;
        Some(std::array::from_fn(
            |i| if axes[i] { limit[i] } else { 0.0 },
        ))
    }

    /// Sets an offset in layout pixels, clamped to the current scroll range.
    #[must_use]
    pub fn set_scroll_offset(&mut self, id: NodeId, offset: [f32; 2]) -> bool {
        if self.kind(id).is_none() {
            return false;
        }
        self.stop_scroll_motion(id) | self.write_scroll(id, offset, self.scroll_limit(id))
    }

    /// Reveals a node through its enclosing scroll views on this surface.
    #[must_use]
    pub fn scroll_into_view(&mut self, root: NodeId, id: NodeId) -> bool {
        if self.has_presentation_flag(id, crate::semantics::SemanticsFlags::HIDDEN) {
            return false;
        }
        let Some(rect) = self.bounds(id) else {
            return false;
        };
        self.reveal_in_scroll_ancestors(root, id, rect)
    }

    fn write_scroll(&mut self, id: NodeId, offset: [f32; 2], limit: [f32; 2]) -> bool {
        let previous = self.scroll_offset(id);
        let offset = std::array::from_fn(|i| {
            let value = if offset[i].is_finite() {
                offset[i]
            } else {
                previous[i]
            };
            value.clamp(limit[i].min(0.0), limit[i].max(0.0))
        });
        let changed = update_sparse(
            &mut self.scroll_offsets,
            id,
            (offset != [0.0; 2]).then_some(offset),
        );
        self.spatial_changed(id, changed)
    }

    pub(crate) fn reclamp_scroll(&mut self, id: NodeId) {
        if self.write_scroll(id, self.scroll_offset(id), self.scroll_limit(id)) {
            self.stop_scroll_motion(id);
        }
    }

    pub(crate) fn scroll_by(&mut self, id: NodeId, delta: [f32; 2], reveal: bool) -> bool {
        let Some(style) = self.styles.flags.get(id).copied() else {
            return false;
        };
        let previous = self.scroll_offset(id);
        let sum = std::array::from_fn(|i| previous[i] + delta[i]);
        let limit = self.measured_scroll_limit(id).unwrap_or_else(|| {
            let axes = style.scroll_axes();
            std::array::from_fn(|i| {
                if axes[i] && reveal && sum[i].is_finite() {
                    sum[i]
                } else {
                    previous[i]
                }
            })
        });
        self.write_scroll(id, sum, limit)
    }

    pub(crate) fn stop_scroll_motion(&mut self, id: NodeId) -> bool {
        let changed = self
            .scroll_motion
            .tracks
            .remove(&id)
            .is_some_and(|track| track.overshoot != [0.0; 2]);
        self.spatial_changed(id, changed)
    }

    pub(crate) fn visual_scroll_offset(&self, id: NodeId) -> [f32; 2] {
        let offset = self.scroll_offset(id);
        match self.scroll_motion.tracks.get(&id) {
            Some(track) => std::array::from_fn(|i| offset[i] + track.overshoot[i]),
            None => offset,
        }
    }

    pub(crate) fn scroll_contains(&self, id: NodeId, delta: [f32; 2]) -> bool {
        self.styles.flags.get(id).is_some_and(|style| {
            style.overscroll_behavior == OverscrollBehavior::Contain
                && style
                    .scroll_axes()
                    .into_iter()
                    .zip(delta)
                    .any(|(scrolls, step)| scrolls && step != 0.0 && step.is_finite())
        })
    }

    pub(crate) fn route_smooth_wheel(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        path: &[NodeId],
        delta: [f32; 2],
    ) -> bool {
        let owner = (root, pointer);
        let mut delta = delta.map(|step| if step.is_finite() { step } else { 0.0 });
        if delta == [0.0; 2] {
            return false;
        }
        let mut consumed = false;
        let mut fallback = [None; 2];
        let elastic = !self.reduced_motion();
        for &hit in path {
            let id = self.wheel_scroll_target(hit);
            let mut scrolled = false;
            if self.styles.flags[id].scrolls() {
                let overshoot = self.scroll_motion.tracks.get(&id).and_then(|track| {
                    track
                        .wheel
                        .filter(|wheel| wheel.owner == owner)
                        .map(|_| track.overshoot)
                });
                if let Some(old) = overshoot.filter(|_| elastic) {
                    let unwind = std::array::from_fn(|i| {
                        if delta[i] * old[i] < 0.0 {
                            delta[i].abs().min(old[i].abs()).copysign(delta[i])
                        } else {
                            0.0
                        }
                    });
                    scrolled |= self.wheel_overshoot(id, owner, unwind);
                    for i in 0..2 {
                        delta[i] -= unwind[i];
                    }
                } else {
                    scrolled |= self.stop_scroll_motion(id);
                }

                let before = self.scroll_offset(id);
                scrolled |= self.scroll_by(id, delta, false);
                let after = self.scroll_offset(id);
                for i in 0..2 {
                    delta[i] -= after[i] - before[i];
                }
                let axes = self.styles.flags[id].scroll_axes();
                let limit = self.scroll_limit(id);
                if self.scroll_contains(id, delta) {
                    if elastic {
                        scrolled |= self.wheel_overshoot(
                            id,
                            owner,
                            std::array::from_fn(|i| if limit[i] != 0.0 { delta[i] } else { 0.0 }),
                        );
                    }
                    for (step, scrolls) in delta.iter_mut().zip(axes) {
                        if scrolls {
                            *step = 0.0;
                        }
                    }
                    consumed = true;
                } else if elastic {
                    for i in 0..2 {
                        if limit[i] != 0.0 && delta[i] != 0.0 {
                            fallback[i].get_or_insert(id);
                        }
                    }
                }
            }
            if !scrolled && self.trigger(hit, &EventKind::Wheel, pointer.source()) {
                return true;
            }
            consumed |= scrolled;
            if delta.into_iter().all(|step| step.abs() < 0.01) {
                return consumed;
            }
        }
        for (i, id) in fallback.into_iter().enumerate() {
            if let Some(id) = id {
                let mut local = [0.0; 2];
                local[i] = delta[i];
                consumed |= self.wheel_overshoot(id, owner, local);
            }
        }
        consumed
    }

    fn wheel_overshoot(&mut self, id: NodeId, owner: (NodeId, PointerId), delta: [f32; 2]) -> bool {
        if delta == [0.0; 2] {
            return false;
        }
        let changed = self.touch_scroll(id, delta);
        let Some(track) = self.scroll_motion.tracks.get_mut(&id) else {
            return changed;
        };
        if track.overshoot == [0.0; 2] {
            self.scroll_motion.tracks.remove(&id);
            return changed;
        }
        track.wheel = Some(WheelHold {
            owner,
            idle_left: (!self.scroll_motion.phased_wheels.contains(&owner))
                .then_some(WHEEL_IDLE_SECONDS),
        });
        true
    }

    pub(crate) fn begin_smooth_wheel(&mut self, root: NodeId, pointer: PointerId) -> bool {
        let released = self.finish_smooth_wheel(root, pointer);
        self.scroll_motion.phased_wheels.insert((root, pointer));
        released
    }

    pub(crate) fn finish_smooth_wheel(&mut self, root: NodeId, pointer: PointerId) -> bool {
        let owner = (root, pointer);
        self.scroll_motion.phased_wheels.remove(&owner);
        let mut released = false;
        for track in self.scroll_motion.tracks.values_mut() {
            if track.held && track.wheel.is_some_and(|wheel| wheel.owner == owner) {
                track.release([0.0; 2]);
                released = true;
            }
        }
        released
    }

    pub(crate) fn touch_scroll(&mut self, id: NodeId, delta: [f32; 2]) -> bool {
        let Some(style) = self.styles.flags.get(id).copied() else {
            return false;
        };
        let axes = style.scroll_axes();
        if self.reduced_motion() {
            return self.scroll_by(id, delta, false);
        }
        let before = self.scroll_offset(id);
        let limit = self.scroll_limit(id);
        let track = self.scroll_motion.tracks.entry(id).or_default();
        track.held = true;
        track.wheel = None;
        track.velocity = [0.0; 2];
        track.rebound = [None; 2];
        let previous = track.overshoot;
        let delta = std::array::from_fn(|i| {
            let step = delta[i];
            if !axes[i] || limit[i] == 0.0 || !step.is_finite() {
                track.overshoot[i] = 0.0;
                return 0.0;
            }
            if step * track.overshoot[i] < 0.0 {
                let unwind = step.abs().min(track.overshoot[i].abs()).copysign(step);
                track.overshoot[i] += unwind;
                step - unwind
            } else {
                step
            }
        });
        let moved = self.scroll_by(id, delta, false);
        let after = self.scroll_offset(id);
        let track = self.scroll_motion.tracks.entry(id).or_default();
        for i in 0..2 {
            let remainder = delta[i] - (after[i] - before[i]);
            track.overshoot[i] =
                (track.overshoot[i] + remainder * 0.28).clamp(-MAX_OVERSHOOT, MAX_OVERSHOOT);
        }
        let changed = track.overshoot != previous;
        moved | self.spatial_changed(id, changed)
    }

    pub(crate) fn release_touch_scroll(&mut self, id: NodeId, velocity: [f32; 2]) {
        let axes = self
            .styles
            .flags
            .get(id)
            .map_or([false; 2], |style| style.scroll_axes());
        if self.reduced_motion() || !axes.into_iter().any(|scroll| scroll) {
            self.stop_scroll_motion(id);
            return;
        }
        let track = self.scroll_motion.tracks.entry(id).or_default();
        track.wheel = None;
        track.release(std::array::from_fn(
            |i| if axes[i] { velocity[i] } else { 0.0 },
        ));
        if track.overshoot == [0.0; 2] && track.velocity == [0.0; 2] {
            self.scroll_motion.tracks.remove(&id);
        }
    }

    pub(crate) fn tick_scroll_motion(&mut self, dt: f32) -> bool {
        if self.scroll_motion.tracks.is_empty() || dt <= 0.0 && !self.reduced_motion() {
            return false;
        }
        let mut tracks = mem::take(&mut self.scroll_motion.tracks);
        let mut retained = mem::take(&mut self.scroll_motion.resting);
        let reduced = self.reduced_motion();
        let mut changed = false;
        for (id, mut track) in tracks.drain() {
            let active = !reduced
                && self
                    .styles
                    .flags
                    .get(id)
                    .is_some_and(|flags| flags.scrolls())
                && self.is_available(id);
            if !active {
                changed |= self.spatial_changed(id, track.overshoot != [0.0; 2]);
                continue;
            }
            let mut track_dt = dt;
            if track.held
                && let Some(idle_left) = track
                    .wheel
                    .as_mut()
                    .and_then(|wheel| wheel.idle_left.as_mut())
            {
                *idle_left -= dt;
                if *idle_left <= 0.0 {
                    // Some platform backends send pixel deltas without a terminal phase.
                    track_dt = -*idle_left;
                    track.release([0.0; 2]);
                }
            }
            if !track.held {
                let decay = (-DECAY * track_dt).exp();
                let step = -(-DECAY * track_dt).exp_m1() / DECAY;
                let before = self.scroll_offset(id);
                let delta = track.velocity.map(|v| v * step);
                changed |= self.scroll_by(id, delta, false);
                let after = self.scroll_offset(id);
                let old = track.overshoot;
                for i in 0..2 {
                    let rest = delta[i] - (after[i] - before[i]);
                    // At a bound, transfer residual travel to the damped spring.
                    if rest.abs() > 0.01 {
                        track.rebound[i] = Some(Rebound {
                            start: (rest * 0.12).clamp(-MAX_OVERSHOOT, MAX_OVERSHOOT),
                            elapsed: 0.0,
                        });
                        track.velocity[i] = 0.0;
                    }
                    if let Some(rebound) = &mut track.rebound[i] {
                        rebound.elapsed = (rebound.elapsed + track_dt).min(1.0);
                        let distance = rebound.displacement();
                        if distance.abs() < 0.05 {
                            track.overshoot[i] = 0.0;
                            track.rebound[i] = None;
                        } else {
                            track.overshoot[i] = distance;
                        }
                    }
                    track.velocity[i] *= decay;
                    if track.velocity[i].abs() < 8.0 {
                        track.velocity[i] = 0.0;
                    }
                }
                changed |= self.spatial_changed(id, old != track.overshoot);
            }
            if track.held || track.overshoot != [0.0; 2] || track.velocity != [0.0; 2] {
                retained.insert(id, track);
            }
        }
        self.scroll_motion.tracks = retained;
        self.scroll_motion.resting = tracks;
        changed || self.scroll_motion.running()
    }

    pub(crate) fn cancel_surface_scroll(&mut self, root: NodeId) -> bool {
        self.scroll_motion
            .phased_wheels
            .retain(|&(surface, _)| surface != root);
        self.retire_scroll_tracks(|tree, id, _| {
            tree.is_within(id, root) || tree.layers.surface(tree.routed_root(id)) == Some(root)
        })
    }

    pub(crate) fn stop_unheld_scroll_in(&mut self, root: NodeId) {
        self.retire_scroll_tracks(|tree, id, track| !track.held && tree.is_within(id, root));
    }

    pub(crate) fn stop_blocked_scroll(&mut self, root: NodeId) {
        self.retire_scroll_tracks(|tree, id, _| {
            tree.surface_ancestors(id).any(|node| node == root)
                && !tree.can_interact_in(root, id, crate::behaviors::Interaction::Pointer)
        });
    }

    fn retire_scroll_tracks(
        &mut self,
        matches: impl Fn(&Self, NodeId, &ScrollTrack) -> bool,
    ) -> bool {
        let retired: smallvec::SmallVec<[_; 8]> = self
            .scroll_motion
            .tracks
            .iter()
            .filter_map(|(&id, track)| matches(self, id, track).then_some(id))
            .collect();
        let mut changed = false;
        for id in retired {
            changed |= self.stop_scroll_motion(id);
        }
        changed
    }
}
