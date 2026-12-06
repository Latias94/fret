use fret_render::{Affine2d, Rect};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{Curve, SpringState, TransitionSpec, valid_duration};
use crate::{ChangeSource, DirtyFlags, EventKind, NodeId, OccupantEpoch, UiTree};

#[derive(Debug, Default)]
pub(crate) struct LayoutTransitions {
    specs: FxHashMap<NodeId, TransitionSpec>,
    tracks: FxHashMap<NodeId, Flip>,
    tick_count: u64,
}

#[derive(Debug, Clone, Copy)]
struct Flip {
    occupant: OccupantEpoch,
    translation: [f32; 2],
    scale: [f32; 2],
    track: FlipTrack,
}

#[derive(Debug, Clone, Copy)]
enum FlipTrack {
    Timed {
        spec: TransitionSpec,
        elapsed: f32,
        progress: f32,
    },
    Spring {
        state: SpringState,
        response: f32,
        damping: f32,
    },
}

impl FlipTrack {
    fn new(spec: TransitionSpec) -> Self {
        match spec.curve {
            Curve::Spring { response, damping } => Self::Spring {
                state: SpringState::new(0.0, 1.0),
                response,
                damping,
            },
            _ => Self::Timed {
                spec,
                elapsed: 0.0,
                progress: 0.0,
            },
        }
    }

    fn progress(self) -> f32 {
        match self {
            Self::Timed { progress, .. } => progress,
            Self::Spring { state, .. } => state.pos,
        }
    }

    fn advance(&mut self, seconds: f32) -> bool {
        match self {
            Self::Timed {
                spec,
                elapsed,
                progress,
            } => {
                *elapsed += seconds;
                *progress = spec.curve.sample(*elapsed / spec.duration);
                *elapsed < spec.duration
            }
            Self::Spring {
                state,
                response,
                damping,
            } => {
                state.advance(seconds, *response, *damping);
                !state.settled()
            }
        }
    }
}

impl Flip {
    fn current(self) -> ([f32; 2], [f32; 2]) {
        let progress = self.track.progress();
        (
            self.translation.map(|offset| offset * (1.0 - progress)),
            self.scale.map(|scale| scale + (1.0 - scale) * progress),
        )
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
        let ([x, y], [width, height]) = self.tracks.get(&id)?.current();
        Some(Affine2d::from_cols(
            [width, 0.0],
            [0.0, height],
            [x + bounds.x * (1.0 - width), y + bounds.y * (1.0 - height)],
        ))
    }
}

impl UiTree {
    /// Counts accepted Core animation ticks, including zero-delta ticks.
    pub fn animation_tick_count(&self) -> u64 {
        self.motion.flips.tick_count
    }

    /// The most recent explicit frame epoch accepted by the animation clock.
    pub fn animation_frame_epoch(&self) -> Option<u64> {
        self.motion.frame_epoch
    }

    pub(crate) fn has_surface_motion(&self, root: NodeId) -> bool {
        let on_surface = |id| self.is_presented_on(root, id);
        self.motion.starting.iter().copied().any(on_surface)
            || self
                .motion
                .flips
                .tracks
                .iter()
                .any(|(&id, flip)| self.occupant_epoch(id) == Some(flip.occupant) && on_surface(id))
            || self.motion.active.iter().copied().any(|id| {
                let node = &self.motion.nodes[&id];
                on_surface(id)
                    && !node.frozen
                    && (node.exit_phase.is_some()
                        || node.transitions_need_tick()
                        || node.player.as_ref().is_some_and(|player| {
                            player.waking_timelines(self, id).next().is_some()
                        }))
            })
            || self.text_selection_scroll_active(root)
            || self.scroll_motion.running()
            || self.has_surface_pointer_work(root)
            || self.has_text_effect_work() && self.text_effect_nodes.iter().copied().any(on_surface)
            || self.has_anim_frame_request()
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
        let retired: SmallVec<[_; 8]> = self
            .motion
            .flips
            .tracks
            .keys()
            .copied()
            .filter(|&id| roots.iter().any(|&root| self.is_within(id, root)))
            .collect();
        for id in retired {
            self.retire_flip_occupant(id);
        }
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
        let ([prior_x, prior_y], [prior_w, prior_h]) = self
            .motion
            .flips
            .tracks
            .get(&id)
            .filter(|flip| flip.occupant == occupant)
            .map_or(([0.0; 2], [1.0; 2]), |flip| flip.current());
        let translation = [
            previous.x - bounds.x + prior_x,
            previous.y - bounds.y + prior_y,
        ];
        let scale = [
            previous.width * prior_w / bounds.width,
            previous.height * prior_h / bounds.height,
        ];
        if translation.into_iter().chain(scale).all(f32::is_finite) {
            self.motion.flips.tracks.insert(
                id,
                Flip {
                    occupant,
                    translation,
                    scale,
                    track: FlipTrack::new(spec),
                },
            );
            self.invalidate_flip(id);
        }
    }

    pub(super) fn tick_layout_transitions(&mut self, seconds: f32) -> bool {
        self.motion.flips.tick_count = self.motion.flips.tick_count.wrapping_add(1);
        let reduced = self.reduced_motion();
        let mut changed = SmallVec::<[_; 8]>::new();
        let mut completed = SmallVec::<[_; 8]>::new();
        self.motion.flips.tracks.retain(|&id, flip| {
            let progress = flip.track.progress();
            if reduced || !flip.track.advance(seconds) {
                completed.push((id, flip.occupant));
                false
            } else {
                if flip.track.progress() != progress {
                    changed.push(id);
                }
                true
            }
        });
        let busy = self.motion.flips.running() || !completed.is_empty();
        for id in changed
            .into_iter()
            .chain(completed.iter().map(|&(id, _)| id))
        {
            self.invalidate_flip(id);
        }
        for (id, occupant) in completed {
            if self.occupant_epoch(id) == Some(occupant) {
                let _ = self.trigger(id, &EventKind::TransitionEnd, ChangeSource::Programmatic);
            }
        }
        busy
    }

    fn invalidate_flip(&mut self, id: NodeId) {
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
        assert!(tree.tick_layout_transitions(0.125));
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
        assert!(!tree.tick_layout_transitions(0.5));
        assert!(tree.pending_actions().is_empty());

        tree.layout_transition_changed(row, a, b);
        assert!(tree.tick_layout_transitions(0.5));
        assert!(
            matches!(tree.pending_actions(), [UiAction::Trigger { source, action: ActionId(7), .. }] if *source == row)
        );
    }
}
