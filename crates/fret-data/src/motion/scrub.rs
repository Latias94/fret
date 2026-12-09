use fret_core::{
    MotionSampleLease, NodeId, UiTree,
    behaviors::{KeyframeTrack, TransitionSpec},
};
use rustc_hash::FxHashSet;
use smallvec::SmallVec;
use thiserror::Error;

use crate::{DataStore, PathId, PathPrivacy, UiValue, ValueKind, store::StoreId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ScrubTrackError {
    #[error("scrub input must be a live, public and finite number")]
    InvalidInput,
    #[error("invalid scrub keyframe values or timing")]
    InvalidTrack,
    #[error("the target is unavailable or its motion channel already has a writer")]
    WriterConflict,
    #[error("scrub track belongs to a different DataStore")]
    WrongStore,
    #[error("scrub track no longer owns its target in this tree")]
    RetiredTarget,
}

/// A DataStore path bound to an exclusive, caller-sampled paint track.
#[derive(Debug)]
#[must_use = "retain the binding to refresh and detach it"]
pub struct ScrubTrack {
    store: StoreId,
    input: PathId,
    lease: MotionSampleLease,
    track: KeyframeTrack,
    timing: TransitionSpec,
    stamp: InputStamp,
    dependencies: ScrubDependencies,
    faulted: bool,
    sample: Result<[f32; 4], ScrubTrackError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InputStamp {
    path_revision: Option<u64>,
    privacy_generation: u64,
    store_revision: u64,
}

impl InputStamp {
    fn read(store: &DataStore, path: PathId) -> Self {
        Self {
            path_revision: store.revision(path),
            privacy_generation: store.privacy_generation(),
            store_revision: store.value_revision(),
        }
    }
}

#[derive(Debug, Default)]
struct ScrubDependencies {
    pending: SmallVec<[PathId; 8]>,
    visited: FxHashSet<PathId>,
}

impl ScrubDependencies {
    fn public(&mut self, store: &DataStore, path: PathId) -> bool {
        self.pending.clear();
        self.visited.clear();
        self.pending.push(path);
        while let Some(path) = self.pending.pop() {
            if store.privacy(path) != Some(PathPrivacy::Public) {
                return false;
            }
            let mut dependencies = store.diagnostic_dependencies(path).peekable();
            if dependencies.peek().is_some() && self.visited.insert(path) {
                self.pending.extend(dependencies);
            }
        }
        true
    }
}

impl DataStore {
    /// Binds a public numeric path as normalized progress, clamped to `0..=1`.
    /// Applies the initial sample and reserves all of the track's writer channels.
    pub fn bind_scrubbed_keyframes(
        &self,
        tree: &mut UiTree,
        node: NodeId,
        input: PathId,
        track: KeyframeTrack,
        timing: TransitionSpec,
    ) -> Result<ScrubTrack, ScrubTrackError> {
        if !timing.duration.is_finite()
            || timing.duration < 0.0
            || !timing.curve.is_valid()
            || track.frames().iter().any(|(_, value)| {
                track
                    .property()
                    .encode_sample(value)
                    .is_none_or(|sample| !sample.into_iter().all(f32::is_finite))
            })
        {
            return Err(ScrubTrackError::InvalidTrack);
        }
        let mut dependencies = ScrubDependencies::default();
        let progress = read_progress(
            self,
            input,
            self.path_fault(input).is_some(),
            &mut dependencies,
        )?;
        let sample = sample_track(&track, timing, progress)?;
        let lease = tree
            .lease_motion_sample(node, track.property())
            .ok_or(ScrubTrackError::WriterConflict)?;
        if !tree.write_leased_motion_sample(lease, Some(sample)) {
            tree.release_motion_sample(lease);
            return Err(ScrubTrackError::RetiredTarget);
        }
        Ok(ScrubTrack {
            store: self.id(),
            input,
            lease,
            track,
            timing,
            stamp: InputStamp::read(self, input),
            dependencies,
            faulted: false,
            sample: Ok(sample),
        })
    }
}

impl ScrubTrack {
    /// Refreshes from the published store after a binding flush. Unchanged inputs skip sampling.
    /// An invalid or private input restores the underlying value until a valid revision arrives.
    pub fn refresh(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
    ) -> Result<bool, ScrubTrackError> {
        if store.id() != self.store {
            return Err(ScrubTrackError::WrongStore);
        }
        if !tree.motion_sample_lease_live(self.lease) {
            return Err(ScrubTrackError::RetiredTarget);
        }
        let stamp = InputStamp::read(store, self.input);
        if stamp == self.stamp {
            return self.sample.map(|_| false);
        }
        let faulted = store.path_fault(self.input).is_some();
        let input_changed = stamp.path_revision != self.stamp.path_revision
            || stamp.privacy_generation != self.stamp.privacy_generation
            || faulted != self.faulted;
        self.stamp = stamp;
        self.faulted = faulted;
        if !input_changed {
            return self.sample.map(|_| false);
        }
        let sample = read_progress(store, self.input, faulted, &mut self.dependencies)
            .and_then(|progress| sample_track(&self.track, self.timing, progress));
        let changed = self.sample.ok() != sample.ok();
        if changed && !tree.write_leased_motion_sample(self.lease, sample.ok()) {
            return Err(ScrubTrackError::RetiredTarget);
        }
        self.sample = sample;
        sample.map(|_| changed)
    }

    /// Releases the channels and restores the underlying presentation on the owning tree.
    pub fn detach(&self, tree: &mut UiTree) -> bool {
        tree.release_motion_sample(self.lease)
    }
}

fn read_progress(
    store: &DataStore,
    path: PathId,
    faulted: bool,
    dependencies: &mut ScrubDependencies,
) -> Result<f32, ScrubTrackError> {
    if faulted
        || !matches!(
            store.path_kind(path),
            Some(ValueKind::I64 | ValueKind::U64 | ValueKind::F64)
        )
        || !dependencies.public(store, path)
    {
        return Err(ScrubTrackError::InvalidInput);
    }
    let value = match store.public_value(path) {
        Some(UiValue::I64(value)) => *value as f64,
        Some(UiValue::U64(value)) => *value as f64,
        Some(UiValue::F64(value)) if value.is_finite() => *value,
        _ => return Err(ScrubTrackError::InvalidInput),
    };
    Ok(value.clamp(0.0, 1.0) as f32)
}

fn sample_track(
    track: &KeyframeTrack,
    timing: TransitionSpec,
    progress: f32,
) -> Result<[f32; 4], ScrubTrackError> {
    track
        .sample_at(progress, timing)
        .filter(|sample| sample.iter().copied().all(f32::is_finite))
        .ok_or(ScrubTrackError::InvalidTrack)
}

#[cfg(test)]
mod tests {
    use fret_core::{
        DirtyFlags, NodeKind,
        behaviors::{Animation, Curve, MaterialParam, MotionProperty},
    };

    use crate::expr::CompiledExpr;

    use super::*;

    const TIMING: TransitionSpec = TransitionSpec {
        duration: 1.0,
        curve: Curve::Linear,
    };

    fn opacity_track() -> KeyframeTrack {
        KeyframeTrack::new(
            MotionProperty::Opacity,
            vec![(0.0, 0.0.into()), (1.0, 1.0.into())],
        )
        .unwrap()
    }

    #[test]
    fn scrub_reads_only_published_input_revisions_and_has_no_frame_demand() {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, Default::default());
        let mut store = DataStore::new();
        let source = store.path("source");
        let input = store.path("derived-progress");
        let unrelated = store.path("unrelated");
        assert!(store.set(source, 0.25.into()));
        store
            .replace_computed([(input, Some(CompiledExpr::Direct(source)))])
            .unwrap();
        store.flush(&mut tree);
        let mut scrub = store
            .bind_scrubbed_keyframes(&mut tree, node, input, opacity_track(), TIMING)
            .unwrap();
        assert_eq!(tree.style(node).unwrap().opacity, 0.25);
        assert!(!tree.has_active_animations());
        tree.clear_dirty();

        let last_revision = store.revision(input);
        assert!(store.set(unrelated, 7.into()));
        assert!(store.set(source, 0.75.into()));
        assert_eq!(store.revision(input), last_revision);
        let unchanged = allocation_counter::measure(|| {
            for _ in 0..256 {
                assert_eq!(scrub.refresh(&mut tree, &store), Ok(false));
            }
        });
        assert_eq!(unchanged.bytes_total, 0);
        assert!(tree.dirty_flags(node).is_empty());
        assert_eq!(tree.style(node).unwrap().opacity, 0.25);

        store.flush(&mut tree);
        assert_ne!(store.revision(input), last_revision);
        let refreshed = allocation_counter::measure(|| {
            assert_eq!(scrub.refresh(&mut tree, &store), Ok(true));
        });
        assert_eq!(refreshed.bytes_total, 0);
        assert_eq!(tree.style(node).unwrap().opacity, 0.75);
        assert_eq!(tree.dirty_flags(node), DirtyFlags::PAINT);
        assert!(!tree.tick_animations(1.0));
        assert!(tree.drain_actions().next().is_none());
        assert!(tree.drain_cues().next().is_none());

        tree.clear_dirty();
        let unchanged = allocation_counter::measure(|| {
            assert_eq!(scrub.refresh(&mut tree, &store), Ok(false));
        });
        assert_eq!(unchanged.bytes_total, 0);
        assert!(tree.dirty_flags(node).is_empty());

        assert!(store.set_privacy(source, PathPrivacy::Secret));
        assert_eq!(
            scrub.refresh(&mut tree, &store),
            Err(ScrubTrackError::InvalidInput)
        );
        assert_eq!(tree.style(node).unwrap().opacity, 1.0);
    }

    #[test]
    fn scrub_validates_input_privacy_and_retired_occupants() {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, Default::default());
        let mut store = DataStore::new();
        let path = store.path("progress");
        assert!(store.set(path, false.into()));
        assert!(matches!(
            store.bind_scrubbed_keyframes(&mut tree, node, path, opacity_track(), TIMING),
            Err(ScrubTrackError::InvalidInput)
        ));
        assert!(store.set(path, 0.25.into()));
        let mut scrub = store
            .bind_scrubbed_keyframes(&mut tree, node, path, opacity_track(), TIMING)
            .unwrap();
        let mut foreign = DataStore::new();
        let foreign_path = foreign.path("progress");
        assert_eq!(foreign_path, path);
        assert!(foreign.set(foreign_path, 0.75.into()));
        assert_eq!(
            scrub.refresh(&mut tree, &foreign),
            Err(ScrubTrackError::WrongStore)
        );
        assert_eq!(tree.style(node).unwrap().opacity, 0.25);

        let mut foreign_tree = UiTree::new();
        let foreign_node = foreign_tree.spawn(NodeKind::Box, Default::default());
        assert_eq!(node, foreign_node);
        assert_eq!(
            scrub.refresh(&mut foreign_tree, &store),
            Err(ScrubTrackError::RetiredTarget)
        );
        assert!(!scrub.detach(&mut foreign_tree));
        assert_eq!(foreign_tree.style(foreign_node).unwrap().opacity, 1.0);

        assert!(store.set_privacy(path, PathPrivacy::Secret));
        assert_eq!(
            scrub.refresh(&mut tree, &store),
            Err(ScrubTrackError::InvalidInput)
        );
        assert_eq!(tree.style(node).unwrap().opacity, 1.0);
        assert!(store.set_privacy(path, PathPrivacy::Public));
        assert_eq!(scrub.refresh(&mut tree, &store), Ok(true));
        assert_eq!(tree.style(node).unwrap().opacity, 0.25);

        tree.retire_occupant(node).unwrap();
        assert!(store.set(path, 0.5.into()));
        let current = store
            .bind_scrubbed_keyframes(&mut tree, node, path, opacity_track(), TIMING)
            .unwrap();
        assert_eq!(
            scrub.refresh(&mut tree, &store),
            Err(ScrubTrackError::RetiredTarget)
        );
        assert!(!scrub.detach(&mut tree));
        assert_eq!(tree.style(node).unwrap().opacity, 0.5);
        assert!(current.detach(&mut tree));
        assert_eq!(tree.style(node).unwrap().opacity, 1.0);
    }

    #[test]
    fn scrub_revokes_faulted_input_even_when_the_last_good_value_is_unchanged() {
        use crate::expr::tests::divide;
        use crate::patch::test_support::{BlueprintFixture, arg, node, prop, template};

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let divisor = store.path("divisor");
        assert!(store.set(divisor, 2.0.into()));
        let fixture = BlueprintFixture::default();
        let computed = node(
            "computed",
            [
                arg("progress"),
                fixture.expression(None, divide(1.0, fixture.path("divisor"))),
                prop("type", "float"),
            ],
            [],
        );
        let mut mount = fixture
            .finish([
                node("extern", [arg("divisor"), arg("float")], []),
                computed,
                template("Main", [node("box", [prop("key", "meter")], [])]),
            ])
            .compile(&[])
            .unwrap()
            .mount(&mut tree, &mut store, "Main", Default::default())
            .unwrap();
        let node = tree.find_by_key(mount.root(), "meter").unwrap();
        let input = mount.module_local_path(&store, node, "progress").unwrap();
        let mut scrub = store
            .bind_scrubbed_keyframes(&mut tree, node, input, opacity_track(), TIMING)
            .unwrap();
        let revision = store.revision(input);
        assert_eq!(tree.style(node).unwrap().opacity, 0.5);

        assert!(store.set(divisor, 0.0.into()));
        assert_eq!(scrub.refresh(&mut tree, &store), Ok(false));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(store.revision(input), revision);
        assert_eq!(
            store.path_fault(input),
            Some(crate::expr::EvalFault::ZeroDivisor)
        );
        assert_eq!(
            scrub.refresh(&mut tree, &store),
            Err(ScrubTrackError::InvalidInput)
        );
        assert_eq!(tree.style(node).unwrap().opacity, 1.0);
        tree.clear_dirty();
        let allocations = allocation_counter::measure(|| {
            assert_eq!(
                scrub.refresh(&mut tree, &store),
                Err(ScrubTrackError::InvalidInput)
            );
        });
        assert_eq!(allocations.bytes_total, 0);
        assert!(tree.dirty_flags(node).is_empty());

        assert!(store.set(divisor, 2.0.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(store.revision(input), revision);
        assert_eq!(scrub.refresh(&mut tree, &store), Ok(true));
        assert_eq!(tree.style(node).unwrap().opacity, 0.5);
    }

    #[test]
    fn scrub_rejects_writers_in_both_orders_and_across_component_aliases() {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, Default::default());
        let mut store = DataStore::new();
        let path = store.path("progress");
        assert!(store.set(path, 0.5.into()));
        tree.set_transitions(node, &[(MotionProperty::Opacity, TIMING)]);
        assert!(matches!(
            store.bind_scrubbed_keyframes(&mut tree, node, path, opacity_track(), TIMING),
            Err(ScrubTrackError::WriterConflict)
        ));
        tree.set_transitions(node, &[]);

        let bind = |tree: &mut UiTree, node, property, value: UiValue| {
            let track = KeyframeTrack::new(property, vec![(0.0, value)]).unwrap();
            store.bind_scrubbed_keyframes(tree, node, path, track, TIMING)
        };
        let shadow = bind(&mut tree, node, MotionProperty::ShadowOffsetX, 8.0.into()).unwrap();
        assert!(matches!(
            bind(
                &mut tree,
                node,
                MotionProperty::ShadowOffset,
                UiValue::Vec2([2.0; 2])
            ),
            Err(ScrubTrackError::WriterConflict)
        ));
        assert!(
            bind(&mut tree, node, MotionProperty::ShadowOffsetY, 4.0.into())
                .unwrap()
                .detach(&mut tree)
        );
        tree.set_motion_sample(node, MotionProperty::ShadowOffset, Some([4.0; 4]));
        assert_eq!(
            tree.motion_sample(node, MotionProperty::ShadowOffsetX)
                .unwrap()[0],
            8.0
        );
        assert!(shadow.detach(&mut tree));

        let material = tree.spawn(
            NodeKind::custom(fret_render::MaterialId(1)),
            Default::default(),
        );
        let vector = MotionProperty::MaterialParam(MaterialParam::vec4(16).unwrap());
        let lane = MotionProperty::MaterialParam(MaterialParam::float(24).unwrap());
        let owner = bind(&mut tree, material, vector, UiValue::Vec4([1.0; 4])).unwrap();
        assert!(matches!(
            bind(&mut tree, material, lane, 0.0.into()),
            Err(ScrubTrackError::WriterConflict)
        ));
        tree.set_animation(
            material,
            Some(Animation {
                tracks: vec![KeyframeTrack::new(lane, vec![(1.0, 0.0.into())]).unwrap()],
                ..Animation::default()
            }),
        );
        assert!(!tree.animation_running(material));
        assert_eq!(tree.motion_sample(material, vector), Some([1.0; 4]));
        assert!(owner.detach(&mut tree));
        tree.set_motion_sample(material, vector, Some([1.0; 4]));
        tree.set_motion_sample(material, lane, Some([2.0, 0.0, 0.0, 0.0]));
        assert_eq!(
            tree.motion_sample(material, vector),
            Some([1.0, 1.0, 2.0, 1.0])
        );
        tree.set_motion_sample(material, lane, None);
        assert_eq!(
            tree.motion_sample(material, vector),
            Some([1.0, 1.0, 0.0, 1.0])
        );
    }

    #[test]
    fn warmed_scrub_of_a_dirty_host_scalar_allocates_nothing() {
        let mut tree = UiTree::new();
        let node = tree.spawn(NodeKind::Box, Default::default());
        let mut store = DataStore::new();
        let path = store.path("progress");
        assert!(store.set(path, 0.25.into()));
        let mut scrub = store
            .bind_scrubbed_keyframes(&mut tree, node, path, opacity_track(), TIMING)
            .unwrap();
        let allocations = allocation_counter::measure(|| {
            for value in [0.75, 0.25].into_iter().cycle().take(256) {
                assert!(store.set(path, value.into()));
                assert_eq!(scrub.refresh(&mut tree, &store), Ok(true));
            }
        });
        assert_eq!(allocations.bytes_total, 0);
    }
}
