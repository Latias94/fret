use fret_render::{Affine2d, Rect};
use rustc_hash::FxHashMap;

use super::{Curve, SpringState, TransitionSpec, valid_duration};
use crate::{
    ChangeSource, ClockDomain, DirtyFlags, EventKind, NodeId, OccupantEpoch, UiTree, WakeReason,
};

#[derive(Debug, Default)]
pub(crate) struct LayoutTransitions {
    specs: FxHashMap<NodeId, TransitionSpec>,
    tracks: FxHashMap<NodeId, Flip>,
    changed_scratch: Vec<NodeId>,
    completed_scratch: Vec<(NodeId, OccupantEpoch)>,
    tick_count: u64,
}

/// A FLIP sample in the layout parent's coordinates, before inherited transforms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlipState {
    /// Sampled border box in the layout parent's logical coordinates.
    pub bounds: Rect,
    /// Velocity of x, y, width, and height in logical pixels per second.
    pub velocity: [f32; 4],
}

#[derive(Debug, Clone, Copy)]
struct Flip {
    occupant: OccupantEpoch,
    track: FlipTrack,
}

#[derive(Debug, Clone, Copy)]
struct Sample {
    offset: [f32; 4],
    velocity: [f32; 4],
}

#[derive(Debug, Clone, Copy)]
enum FlipTrack {
    Timed {
        spec: TransitionSpec,
        elapsed: f32,
        initial: [f32; 4],
        correction: [f32; 4],
        sample: Sample,
    },
    Spring {
        axes: [SpringState; 4],
        response: f32,
        damping: f32,
    },
}

impl FlipTrack {
    fn new(spec: TransitionSpec, offset: [f32; 4], velocity: Option<[f32; 4]>) -> Self {
        match spec.curve {
            Curve::Spring { response, damping } => Self::Spring {
                axes: std::array::from_fn(|axis| SpringState {
                    pos: offset[axis],
                    vel: velocity.map_or(0.0, |v| v[axis]),
                    target: 0.0,
                }),
                response,
                damping,
            },
            _ => {
                let slope = spec.curve.slope_at(0.0);
                let correction = velocity.map_or([0.0; 4], |velocity| {
                    std::array::from_fn(|i| velocity[i] * spec.duration + offset[i] * slope)
                });
                Self::Timed {
                    spec,
                    elapsed: 0.0,
                    initial: offset,
                    correction,
                    sample: Sample {
                        offset,
                        velocity: velocity
                            .unwrap_or_else(|| offset.map(|px| -px * slope / spec.duration)),
                    },
                }
            }
        }
    }

    fn sample(self) -> Sample {
        match self {
            Self::Timed { sample, .. } => sample,
            Self::Spring { axes, .. } => Sample {
                offset: axes.map(|spring| spring.pos),
                velocity: axes.map(|spring| spring.vel),
            },
        }
    }

    fn advance(&mut self, seconds: f32) -> bool {
        match self {
            Self::Timed {
                spec,
                elapsed,
                initial,
                correction,
                sample,
            } => {
                if seconds == 0.0 {
                    return true;
                }
                *elapsed += seconds;
                if *elapsed >= spec.duration {
                    return false;
                }
                let t = *elapsed / spec.duration;
                let remaining = 1.0 - spec.curve.sample(t);
                let slope = spec.curve.slope_at(t);
                // This Hermite term matches the incoming tangent and vanishes at the end.
                let blend = t * (1.0 - t).powi(2);
                let blend_slope = (1.0 - t) * (1.0 - 3.0 * t);
                sample.offset =
                    std::array::from_fn(|i| initial[i] * remaining + correction[i] * blend);
                sample.velocity = std::array::from_fn(|i| {
                    (-initial[i] * slope + correction[i] * blend_slope) / spec.duration
                });
                true
            }
            Self::Spring {
                axes,
                response,
                damping,
            } => {
                for axis in axes.iter_mut() {
                    axis.advance(seconds, *response, *damping);
                }
                !axes.iter().all(|axis| axis.settled())
            }
        }
    }
}

impl LayoutTransitions {
    pub(super) fn remove(&mut self, id: NodeId) {
        self.specs.remove(&id);
        self.tracks.remove(&id);
    }

    pub(crate) fn running(&self) -> bool {
        !self.tracks.is_empty()
    }

    pub(crate) fn affine(&self, id: NodeId, bounds: Rect) -> Option<Affine2d> {
        self.projection(id, bounds).map(|(_, resize)| resize)
    }

    pub(crate) fn projection(&self, id: NodeId, bounds: Rect) -> Option<(Rect, Affine2d)> {
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return None;
        }
        let [x, y, dw, dh] = self.tracks.get(&id)?.track.sample().offset;
        let displayed = Rect::new(
            bounds.x + x,
            bounds.y + y,
            bounds.width + dw,
            bounds.height + dh,
        );
        let (width, height) = (
            displayed.width / bounds.width,
            displayed.height / bounds.height,
        );
        let resize = Affine2d::from_cols(
            [width, 0.0],
            [0.0, height],
            [x + bounds.x * (1.0 - width), y + bounds.y * (1.0 - height)],
        );
        Some((displayed, resize))
    }
}

impl UiTree {
    /// Reads the displayed border box and velocity contributed by an active FLIP.
    pub fn flip_state(&self, id: NodeId) -> Option<FlipState> {
        let flip = self.motion.flips.tracks.get(&id)?;
        let rect = self.local_bounds(id)?;
        let Sample {
            offset: [x, y, w, h],
            velocity,
        } = flip.track.sample();
        Some(FlipState {
            bounds: Rect::new(rect.x + x, rect.y + y, rect.width + w, rect.height + h),
            velocity,
        })
    }

    /// Counts accepted Core animation ticks, including zero-delta ticks.
    pub fn animation_tick_count(&self) -> u64 {
        self.motion.flips.tick_count
    }

    /// The most recent explicit frame epoch accepted by the animation clock.
    pub fn animation_frame_epoch(&self) -> Option<u64> {
        self.motion.frame_epoch
    }

    pub(crate) fn any_surface_motion(
        &self,
        root: NodeId,
        mut accepts: impl FnMut(WakeReason, Option<NodeId>) -> bool,
    ) -> bool {
        let on_surface = |id| self.is_presented_on(root, id);
        self.motion
            .starting
            .iter()
            .copied()
            .any(|id| on_surface(id) && accepts(WakeReason::Entrance, Some(id)))
            || self.motion.flips.tracks.iter().any(|(&id, flip)| {
                self.occupant_epoch(id) == Some(flip.occupant)
                    && on_surface(id)
                    && accepts(WakeReason::Flip, Some(id))
            })
            || self.motion.active.iter().copied().any(|id| {
                let node = &self.motion.nodes[&id];
                on_surface(id)
                    && !node.frozen
                    && (node.exit_phase.is_some() && accepts(WakeReason::Exit, Some(id))
                        || node.transitions_need_tick()
                            && accepts(WakeReason::Transition, Some(id))
                        || node.player.as_ref().is_some_and(|player| {
                            player.waking_timelines(self, id).next().is_some()
                        }) && accepts(WakeReason::Animation, Some(id)))
            })
            || self.text_selection_scroll_active(root)
                && accepts(WakeReason::TextSelectionScroll, self.focused())
            || self.scroll_motion.running_on(root, on_surface) && accepts(WakeReason::Scroll, None)
            || self.has_surface_pointer_work(root) && accepts(WakeReason::PointerWork, None)
            || !self.reduced_motion()
                && self.text_effect_nodes.iter().copied().any(|id| {
                    on_surface(id)
                        && self.text_effect_visible(id, true)
                        && accepts(WakeReason::TextEffect, Some(id))
                })
    }

    /// Animates subsequent layout changes with an independent paint-space transform.
    pub fn set_layout_transition(&mut self, id: NodeId, spec: Option<TransitionSpec>) {
        if self.kind(id).is_none() {
            return;
        }
        if let Some(spec) = spec.filter(|spec| valid_duration(spec.duration)) {
            self.motion.flips.specs.insert(id, spec);
        } else {
            self.motion.flips.specs.remove(&id);
            self.retire_flip_occupant(id);
        }
    }

    pub(crate) fn retire_flip_occupant(&mut self, id: NodeId) {
        if self.motion.flips.tracks.remove(&id).is_some() {
            self.invalidate_flip(id);
        }
    }

    pub(crate) fn retire_subtree_flips(&mut self, roots: &[NodeId]) {
        let mut retired = std::mem::take(&mut self.motion.flips.changed_scratch);
        retired.extend(
            self.motion
                .flips
                .tracks
                .keys()
                .copied()
                .filter(|&id| roots.iter().any(|&root| self.is_within(id, root))),
        );
        for id in retired.drain(..) {
            self.retire_flip_occupant(id);
        }
        self.motion.flips.changed_scratch = retired;
    }

    pub(crate) fn layout_transition_changed(&mut self, id: NodeId, previous: Rect, bounds: Rect) {
        let Some(&spec) = self.motion.flips.specs.get(&id) else {
            return;
        };
        let Some(occupant) = self.occupant_epoch(id) else {
            return;
        };
        if self.reduced_motion()
            || previous.width <= 0.0
            || previous.height <= 0.0
            || bounds.width <= 0.0
            || bounds.height <= 0.0
        {
            self.retire_flip_occupant(id);
            return;
        }
        let prior = self
            .motion
            .flips
            .tracks
            .get(&id)
            .filter(|flip| flip.occupant == occupant)
            .map(|flip| flip.track.sample());
        let delta = [
            previous.x - bounds.x,
            previous.y - bounds.y,
            previous.width - bounds.width,
            previous.height - bounds.height,
        ];
        // The track carries a displayed rectangle and its tangent in parent coordinates.
        // The pivot and resize both follow that rectangle when the node's mapping is composed.
        let offset = prior.map_or(delta, |sample| {
            std::array::from_fn(|i| delta[i] + sample.offset[i])
        });
        if offset.into_iter().all(f32::is_finite) {
            self.motion.flips.tracks.insert(
                id,
                Flip {
                    occupant,
                    track: FlipTrack::new(spec, offset, prior.map(|sample| sample.velocity)),
                },
            );
            self.invalidate_flip(id);
        }
    }

    pub(super) fn tick_layout_transitions(&mut self, deltas: [f32; 2]) -> bool {
        self.motion.flips.tick_count = self.motion.flips.tick_count.wrapping_add(1);
        let reduced = self.reduced_motion();
        let mut changed = std::mem::take(&mut self.motion.flips.changed_scratch);
        let mut completed = std::mem::take(&mut self.motion.flips.completed_scratch);
        let nodes = &self.motion.nodes;
        self.motion.flips.tracks.retain(|&id, flip| {
            let clock = nodes.get(&id).map_or(ClockDomain::Real, |node| node.clock);
            let offset = flip.track.sample().offset;
            if reduced || !flip.track.advance(deltas[clock.index()]) {
                completed.push((id, flip.occupant));
                false
            } else {
                if flip.track.sample().offset != offset {
                    changed.push(id);
                }
                true
            }
        });
        let busy = self.motion.flips.running() || !completed.is_empty();
        for id in changed.drain(..).chain(completed.iter().map(|&(id, _)| id)) {
            self.invalidate_flip(id);
        }
        for (id, occupant) in completed.drain(..) {
            if self.occupant_epoch(id) == Some(occupant) {
                let _ = self.trigger(id, &EventKind::TransitionEnd, ChangeSource::Programmatic);
            }
        }
        self.motion.flips.changed_scratch = changed;
        self.motion.flips.completed_scratch = completed;
        busy
    }

    fn invalidate_flip(&mut self, id: NodeId) {
        self.request_placement_refresh(id);
        self.invalidate_affines();
        self.invalidate_pointer_geometry();
        self.mark_semantic_geometry(id);
        self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::HIT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ActionId, NodeKind, UiAction, WakeDemand};

    #[test]
    fn recycled_slot_cannot_complete_an_earlier_flip() {
        let mut tree = UiTree::new();
        let surface = tree.spawn(NodeKind::Box, Default::default());
        let unused = tree.spawn(NodeKind::Box, Default::default());
        let row = tree
            .spawn_child(surface, NodeKind::Box, Default::default())
            .unwrap();
        let original = tree.occupant_id(row).unwrap();
        let a = Rect::new(0.0, 0.0, 24.0, 24.0);
        let b = a.translated([30.0, 0.0]);
        tree.set_event_actions(row, &[(EventKind::TransitionEnd, ActionId(7))]);
        tree.set_layout_transition(
            row,
            Some(TransitionSpec {
                duration: 0.5,
                curve: Curve::Linear,
            }),
        );
        tree.layout_transition_changed(row, a, b);
        assert!(tree.tick_layout_transitions([0.125; 2]));
        assert_eq!(
            tree.surface_wake_demand(surface, 0).demand,
            WakeDemand::ContinuousFrame
        );
        assert_eq!(
            tree.surface_wake_demand(unused, 0).demand,
            WakeDemand::Parked
        );

        let middle = tree.retire_occupant(row).unwrap();
        let current = tree.retire_occupant(row).unwrap();
        assert!(current.get() > middle.get() && middle.get() > original.epoch.get());
        assert!(!original.is_live_in(&tree));
        assert!(tree.motion.flips.affine(row, a).is_none());
        assert_eq!(
            tree.surface_wake_demand(surface, 0).demand,
            WakeDemand::Parked
        );
        assert!(!tree.tick_layout_transitions([0.5; 2]));
        assert!(tree.pending_actions().is_empty());

        tree.layout_transition_changed(row, a, b);
        assert!(tree.tick_layout_transitions([0.5; 2]));
        assert!(
            matches!(tree.pending_actions(), [UiAction::Trigger { source, action: ActionId(7), .. }] if *source == row)
        );
    }
}
