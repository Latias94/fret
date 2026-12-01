use fret_render::{Affine2d, Rect};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{Curve, SpringState, TransitionSpec, valid_duration};
use crate::{ChangeSource, DirtyFlags, EventKind, NodeId, UiTree};

#[derive(Debug, Default)]
pub(crate) struct LayoutTransitions {
    specs: FxHashMap<NodeId, TransitionSpec>,
    tracks: FxHashMap<NodeId, Flip>,
}

#[derive(Debug, Clone, Copy)]
struct Flip {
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
    /// Animates subsequent layout changes with an independent paint-space transform.
    pub fn set_layout_transition(&mut self, id: NodeId, spec: Option<TransitionSpec>) {
        if self.kind(id).is_none() {
            return;
        }
        if let Some(spec) = spec.filter(|spec| valid_duration(spec.duration)) {
            self.motion.flips.specs.insert(id, spec);
        } else {
            self.motion.flips.specs.remove(&id);
            if self.motion.flips.tracks.remove(&id).is_some() {
                self.invalidate_flip(id);
            }
        }
    }

    pub(crate) fn layout_transition_changed(&mut self, id: NodeId, previous: Rect, bounds: Rect) {
        let Some(&spec) = self.motion.flips.specs.get(&id) else {
            return;
        };
        if self.reduced_motion()
            || previous.width <= 0.0
            || previous.height <= 0.0
            || bounds.width <= 0.0
            || bounds.height <= 0.0
        {
            if self.motion.flips.tracks.remove(&id).is_some() {
                self.invalidate_flip(id);
            }
            return;
        }
        let ([prior_x, prior_y], [prior_w, prior_h]) = self
            .motion
            .flips
            .tracks
            .get(&id)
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
                    translation,
                    scale,
                    track: FlipTrack::new(spec),
                },
            );
            self.invalidate_flip(id);
        }
    }

    pub(super) fn tick_layout_transitions(&mut self, seconds: f32) -> bool {
        let reduced = self.reduced_motion();
        let mut changed = SmallVec::<[_; 8]>::new();
        let mut completed = SmallVec::<[_; 8]>::new();
        self.motion.flips.tracks.retain(|&id, flip| {
            let progress = flip.track.progress();
            if reduced || !flip.track.advance(seconds) {
                completed.push(id);
                false
            } else {
                if flip.track.progress() != progress {
                    changed.push(id);
                }
                true
            }
        });
        let busy = self.motion.flips.running() || !completed.is_empty();
        for &id in changed.iter().chain(&completed) {
            self.invalidate_flip(id);
        }
        for id in completed {
            let _ = self.trigger(id, &EventKind::TransitionEnd, ChangeSource::Programmatic);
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
