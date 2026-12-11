use fret_render::Rect;
use rustc_hash::FxHashMap;

use super::{TransitionSpec, curve::CurveTrack, spring::Epsilon, valid_duration};
use crate::{
    ChangeSource, ClockDomain, DirtyFlags, EventKind, FlipMode, NodeId, OccupantEpoch, UiTree,
    WakeDemand, WakeReason, spatial::FlipProjection,
};

#[derive(Debug, Default)]
pub(crate) struct LayoutTransitions {
    specs: FxHashMap<NodeId, (TransitionSpec, FlipMode)>,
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
    track: CurveTrack,
    mode: FlipMode,
}

impl Flip {
    fn project(self, layout: Rect, [x, y, width, height]: [f32; 4]) -> FlipProjection {
        let [rest_x, rest_y, _, _] = self.track.target();
        FlipProjection {
            bounds: Rect::new(
                layout.x + (x - rest_x),
                layout.y + (y - rest_y),
                width.max(0.0),
                height.max(0.0),
            ),
            mode: self.mode,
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

    pub(crate) fn contains(&self, id: NodeId) -> bool {
        self.tracks.contains_key(&id)
    }

    pub(super) fn running_within(&self, tree: &UiTree, root: NodeId) -> bool {
        self.tracks
            .keys()
            .any(|&node| tree.is_lexically_within(node, root))
    }

    pub(crate) fn projection(&self, id: NodeId, bounds: Rect) -> Option<FlipProjection> {
        let flip = self.live_projection(id, bounds)?;
        Some(flip.project(bounds, flip.track.sample().position))
    }

    pub(crate) fn endpoints(&self, id: NodeId, bounds: Rect) -> Option<[FlipProjection; 2]> {
        let flip = self.live_projection(id, bounds)?;
        Some(
            [flip.track.start().position, flip.track.target()]
                .map(|pose| flip.project(bounds, pose)),
        )
    }

    fn live_projection(&self, id: NodeId, bounds: Rect) -> Option<Flip> {
        (bounds.width > 0.0 && bounds.height > 0.0).then(|| self.tracks.get(&id).copied())?
    }
}

impl UiTree {
    /// Reads the displayed border box and velocity contributed by an active FLIP.
    pub fn flip_state(&self, id: NodeId) -> Option<FlipState> {
        let sample = self.motion.flips.tracks.get(&id)?.track.sample();
        let [x, y, width, height] = sample.position;
        Some(FlipState {
            bounds: Rect::new(x, y, width.max(0.0), height.max(0.0)),
            velocity: sample.velocity,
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
        now: u64,
        mut accepts: impl FnMut(WakeReason, Option<NodeId>, WakeDemand) -> bool,
    ) -> bool {
        use WakeDemand::ContinuousFrame;
        let on_surface = |id| self.is_presented_on(root, id);
        self.motion
            .starting
            .iter()
            .copied()
            .any(|id| on_surface(id) && accepts(WakeReason::Entrance, Some(id), ContinuousFrame))
            || self.motion.flips.tracks.iter().any(|(&id, flip)| {
                self.occupant_epoch(id) == Some(flip.occupant)
                    && on_surface(id)
                    && accepts(WakeReason::Flip, Some(id), ContinuousFrame)
            })
            || self.motion.active.iter().copied().any(|id| {
                let node = &self.motion.nodes[&id];
                on_surface(id)
                    && !node.frozen
                    && (node.exit_needs_frame()
                        && accepts(WakeReason::Exit, Some(id), ContinuousFrame)
                        || node.transitions_need_frame()
                            && accepts(WakeReason::Transition, Some(id), ContinuousFrame)
                        || node.player.as_ref().is_some_and(|player| {
                            player.waking_timelines(self, id).any(|(timeline, exit)| {
                                let reason = if exit {
                                    WakeReason::Exit
                                } else {
                                    WakeReason::Animation
                                };
                                accepts(reason, Some(id), timeline.wake(self, node.clock, now))
                            })
                        }))
            })
            || self.text_selection_scroll_active(root)
                && accepts(
                    WakeReason::TextSelectionScroll,
                    self.focused(),
                    ContinuousFrame,
                )
            || self.scroll_motion.running_on(root, on_surface)
                && accepts(WakeReason::Scroll, None, ContinuousFrame)
            || self.has_surface_pointer_work(root)
                && accepts(WakeReason::PointerWork, None, ContinuousFrame)
            || !self.reduced_motion()
                && self.text_effect_nodes.iter().copied().any(|id| {
                    on_surface(id)
                        && self.text_effect_visible(id, true)
                        && accepts(WakeReason::TextEffect, Some(id), ContinuousFrame)
                })
    }

    /// Animates subsequent layout changes, redrawing each sampled border box.
    pub fn set_layout_transition(&mut self, id: NodeId, spec: Option<TransitionSpec>) {
        self.set_layout_transition_with_mode(id, spec, FlipMode::Redraw);
    }

    /// Chooses the paint policy for subsequent layout transitions.
    pub fn set_layout_transition_with_mode(
        &mut self,
        id: NodeId,
        spec: Option<TransitionSpec>,
        mode: FlipMode,
    ) {
        if self.kind(id).is_none() {
            return;
        }
        if let Some(spec) = spec.filter(|spec| valid_duration(spec.duration)) {
            self.motion.flips.specs.insert(id, (spec, mode));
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
        let Some(&(spec, mode)) = self.motion.flips.specs.get(&id) else {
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
            .map(|flip| flip.track);
        let from = prior.map_or(
            [previous.x, previous.y, previous.width, previous.height],
            |track| track.sample().position,
        );
        let target = [bounds.x, bounds.y, bounds.width, bounds.height];
        if from.into_iter().chain(target).all(f32::is_finite)
            && let Some(track) = CurveTrack::new(spec, from, target, prior, Epsilon::PIXELS)
        {
            self.motion.flips.tracks.insert(
                id,
                Flip {
                    occupant,
                    track,
                    mode,
                },
            );
            self.invalidate_flip(id);
        } else {
            self.retire_flip_occupant(id);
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
            let offset = flip.track.sample().position;
            if reduced || !flip.track.advance(deltas[clock.index()]) {
                completed.push((id, flip.occupant));
                false
            } else {
                if flip.track.sample().position != offset {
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
    use crate::{ActionId, NodeKind, UiAction, behaviors::Curve};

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
        assert!(tree.motion.flips.projection(row, a).is_none());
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
