use std::time::Duration;

use fret_core::{
    FrameClockSample, FrameStage, NodeId, NodeKind, UiTree,
    layout::{AvailableSpace, LayoutPass, Size},
    paint::PaintOverlay,
    text::{ResolvedTextStyle, TextLayoutCache},
};
use fret_data::{
    BlueprintError, DataStore,
    frame::{PublishedBatch, SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult},
    patch::{MountDelta, MountedBlueprint},
};
use smallvec::SmallVec;

use crate::BaseRuntime;

/// Runs a hostless retained surface frame with Base controls.
#[derive(Debug)]
pub struct UiSurfaceRuntime<'a> {
    pub frame: SurfaceFrame<'a>,
    pub controls: &'a mut BaseRuntime,
    advanced: bool,
    metrics: Option<SurfaceFrameInput>,
    clock: Option<FrameClockSample>,
}

impl<'a> UiSurfaceRuntime<'a> {
    pub fn new(frame: SurfaceFrame<'a>, controls: &'a mut BaseRuntime) -> Self {
        Self {
            frame,
            controls,
            advanced: false,
            metrics: None,
            clock: None,
        }
    }

    /// Supplies a clock sample shared by every projection of this tree frame.
    pub fn with_clock(mut self, clock: FrameClockSample) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Stages updated dimensions with the next mount publication.
    pub fn set_frame_metrics(&mut self, input: SurfaceFrameInput) {
        self.metrics = Some(input);
    }

    /// Advances the control clock once for this frame. Call before `flush` when
    /// driving a split frame so timed writes are visible to mounted bindings.
    pub fn advance(&mut self, dt: Duration) {
        if !self.advanced {
            if let Some(clock) = self.clock {
                self.controls
                    .advance_for_frame(self.frame.tree, self.frame.store, clock);
            } else {
                advance_base(self.controls, self.frame.tree, self.frame.store, dt);
            }
            self.advanced = true;
        }
    }

    pub fn step<'mount>(
        self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.step_with_measure(input, mounts, |_, _, _, _, _| Size::ZERO)
    }

    /// Runs the default embedded frame and includes application paint in its retained draw stream.
    pub fn step_with_overlay<'mount>(
        self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        overlay: &mut dyn PaintOverlay,
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.step_with_layout(
            input,
            |runtime| runtime.flush(mounts),
            SurfaceFrameInput::layout,
            Some(overlay),
        )
    }

    /// Flushes mounted controls and retained values before layout and paint.
    pub fn step_with_measure<'mount>(
        self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        mut measure: impl FnMut(
            NodeId,
            &NodeKind,
            ResolvedTextStyle<'_>,
            Size<Option<f32>>,
            Size<AvailableSpace>,
        ) -> Size<f32>,
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.step_with_layout(
            input,
            |runtime| runtime.flush(mounts),
            |input, tree, text| input.layout_with_measure(tree, text, &mut measure),
            None,
        )
    }

    fn step_with_layout(
        mut self,
        input: SurfaceFrameInput,
        flush: impl FnOnce(&mut Self) -> Result<(), BlueprintError>,
        mut layout: impl FnMut(SurfaceFrameInput, &mut UiTree, &mut TextLayoutCache),
        overlay: Option<&mut dyn PaintOverlay>,
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.set_frame_metrics(input);
        flush(&mut self)?;
        Ok(self.finish_with_context(
            input,
            (),
            |(), input, tree, text| layout(input, tree, text),
            |()| overlay,
        ))
    }

    /// Runs an embedded frame and dispatches tracked changes before layout.
    pub fn step_with_mount_deltas<'mount>(
        self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.step_with_layout(
            input,
            |runtime| runtime.flush_with_mount_deltas(mounts, receive),
            SurfaceFrameInput::layout,
            None,
        )
    }

    /// Runs an embedded frame with tracked changes and an application paint overlay.
    pub fn step_with_overlay_and_mount_deltas<'mount>(
        self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        overlay: &mut dyn PaintOverlay,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.step_with_layout(
            input,
            |runtime| runtime.flush_with_mount_deltas(mounts, receive),
            SurfaceFrameInput::layout,
            Some(overlay),
        )
    }

    /// Synchronizes mounts and control models before an input-frame layout or paint.
    pub fn flush<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<(), BlueprintError> {
        self.flush_mounts(
            mounts,
            None::<fn(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta)>,
            false,
        )
        .map(|_| ())
    }

    /// Broadcasts tracked, nonempty mount changes to an external controller before layout.
    /// A mount whose root was removed also delivers its final delta.
    pub fn flush_with_mount_deltas<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<(), BlueprintError> {
        self.flush_mounts(mounts, Some(receive), false).map(|_| ())
    }

    /// Publishes pending authored edits and returns their host effects after commit.
    pub fn publish<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<PublishedBatch, BlueprintError> {
        self.flush_mounts(mounts, Some(receive), true)
    }

    /// Refreshes bindings, virtual rows, and hit geometry before dispatching input.
    pub fn refresh_for_input<'mount>(
        &mut self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<(), BlueprintError> {
        self.set_frame_metrics(input);
        self.flush(mounts)?;
        self.layout_for_input(input, SurfaceFrameInput::layout);
        Ok(())
    }

    /// Refreshes the pre-layout control projections after a caller's mount publication.
    pub fn refresh_input_state(&mut self) {
        self.controls.settle_logical_focus(self.frame.tree);
        self.controls
            .sync_tree_view_layout(self.frame.tree, self.frame.store);
    }

    /// Resolves hit geometry with caller-provided measurement after publication.
    pub fn layout_for_input(
        &mut self,
        input: SurfaceFrameInput,
        layout: impl FnMut(SurfaceFrameInput, &mut UiTree, &mut TextLayoutCache),
    ) {
        self.refresh_input_state();
        solve_control_layout(
            self.controls,
            self.frame.tree,
            self.frame.text,
            input,
            layout,
        );
        self.frame.tree.reconcile_active_pointer_hover();
    }

    fn flush_mounts<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        mut receive: Option<impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta)>,
        publish_actions: bool,
    ) -> Result<PublishedBatch, BlueprintError> {
        let SurfaceFrame {
            tree, store, text, ..
        } = &mut self.frame;
        self.controls.check_owner(tree, store)?;
        let mut mounts: SmallVec<[_; 4]> = mounts.into_iter().collect();
        for mount in &mut mounts {
            if mount.tree_id() == tree.id() {
                self.controls.sync_mount_controls(mount, store);
            }
        }
        let batch = store.publish_surface_frame(
            tree,
            mounts.iter_mut().map(|mount| &mut **mount),
            self.metrics,
            publish_actions,
        );
        let batch = match batch {
            Ok(batch) => batch,
            Err(error) => {
                if let Some(clock) = self.clock {
                    tree.flush_diagnostics(clock.frame_epoch, FrameStage::Publication);
                }
                return Err(error);
            }
        };
        self.metrics = None;

        let mut deltas = SmallVec::<[(usize, MountDelta); 4]>::new();
        for (index, mount) in mounts.iter().enumerate() {
            let delta = mount.take_delta(store);
            self.controls
                .sync_closing_controls(tree, store, mount, &delta.props_changed);
            self.controls.reconcile(tree, store, mount, &delta);
            if receive.is_some() && delta != MountDelta::default() {
                deltas.push((index, delta));
            }
        }
        self.controls.retire_stale_edits(tree);
        self.controls.settle_logical_focus(tree);

        loop {
            let mut synced_outputs = false;
            for mount in &mut mounts {
                if mount.tree_id() == tree.id() {
                    synced_outputs |= self.controls.sync_mount_controls(mount, store);
                }
            }
            if !synced_outputs && !tree.has_dirty_visuals() {
                break;
            }
            store.publish_surface_frame(
                tree,
                mounts.iter_mut().map(|mount| &mut **mount),
                None,
                false,
            )?;
            let mut reconciled = false;
            for (index, mount) in mounts.iter().enumerate() {
                let delta = mount.take_delta(store);
                if delta != MountDelta::default() {
                    self.controls
                        .sync_closing_controls(tree, store, mount, &delta.props_changed);
                    self.controls.reconcile(tree, store, mount, &delta);
                    if receive.is_some() {
                        deltas.push((index, delta));
                    }
                    reconciled = true;
                }
            }
            if reconciled {
                self.controls.retire_stale_edits(tree);
                self.controls.settle_logical_focus(tree);
            }
            if !synced_outputs && !reconciled {
                break;
            }
        }
        if let Some(clock) = self.clock {
            tree.flush_diagnostics(clock.frame_epoch, FrameStage::Publication);
        }
        if let Some(receive) = &mut receive {
            for (index, delta) in deltas {
                receive(tree, store, mounts[index], &delta);
            }
        }
        text.prune_removed(tree);
        Ok(batch)
    }

    /// Advances time and presents a frame after the caller has flushed its mounts.
    /// A follow-up controller layout uses the default measurement. Use
    /// [`Self::finish_with_context`] when both passes need custom measurement.
    pub fn finish<'overlay>(
        self,
        input: SurfaceFrameInput,
        layout: impl FnOnce(
            SurfaceFrameInput,
            &mut UiTree,
            &mut TextLayoutCache,
        ) -> Option<&'overlay mut dyn PaintOverlay>,
    ) -> SurfaceFrameResult {
        self.finish_with_context(
            input,
            (Some(layout), None),
            |(layout, overlay), input, tree, text| {
                if let Some(layout) = layout.take() {
                    *overlay = layout(input, tree, text);
                } else {
                    input.layout(tree, text);
                }
            },
            |(_, overlay)| overlay,
        )
    }

    /// Presents a flushed frame with shared state for layout and optional overlay paint.
    /// Layout can run twice when controller geometry changes.
    /// Pooled trees use the last measured viewport. A viewport resize schedules
    /// a follow-up frame to update resident rows before painting them.
    pub fn finish_with_context<'overlay, T>(
        mut self,
        mut input: SurfaceFrameInput,
        mut context: T,
        mut layout: impl FnMut(&mut T, SurfaceFrameInput, &mut UiTree, &mut TextLayoutCache),
        overlay: impl FnOnce(T) -> Option<&'overlay mut dyn PaintOverlay>,
    ) -> SurfaceFrameResult {
        let previous_epoch = self.frame.tree.animation_frame_epoch();
        if let Some(clock) = self.clock {
            input = input.with_frame_epoch(clock.frame_epoch);
            input.delta_seconds = clock.dt_seconds;
        }
        if self.clock.is_some() || previous_epoch.is_none() {
            // Unkeyed frames keep the existing ordering of controller timers and layout.
            // With no prior tree epoch, a first keyed frame can also advance here.
            self.advance(elapsed(input));
        }
        self.refresh_input_state();
        let ticks = self.frame.tree.animation_tick_count();
        let frame = SurfaceFrame {
            tree: self.frame.tree,
            store: self.frame.store,
            text: self.frame.text,
            paint_cache: self.frame.paint_cache,
            draw_list: self.frame.draw_list,
        };
        let mut result = frame.finish(input, |input, tree, text| {
            solve_control_layout(self.controls, tree, text, input, |input, tree, text| {
                layout(&mut context, input, tree, text);
            });
            if self.controls.tree_view_layout_changed(tree) {
                tree.request_anim_frame(input.root);
            }
            if let Some(clock) = self.clock
                && tree.diagnostic_sink().is_some()
            {
                tree.record_surface_wake(input.root, clock.monotonic_ns);
                tree.flush_diagnostics(clock.frame_epoch, FrameStage::LayoutAndMotion);
            }
            overlay(context)
        });
        if self.frame.tree.animation_tick_count() != ticks {
            // A SurfaceFrameInput can share an epoch without supplying a full clock sample.
            let epoch = self.frame.tree.animation_frame_epoch();
            let admitted = epoch
                .filter(|_| epoch != previous_epoch)
                .is_none_or(|epoch| {
                    self.controls
                        .accept_frame_epoch(self.frame.tree.id(), epoch)
                });
            if admitted && !self.advanced {
                advance_base(
                    self.controls,
                    self.frame.tree,
                    self.frame.store,
                    elapsed(input),
                );
                result.motion_busy |= self.frame.tree.has_dirty_surface_visuals(input.root);
            }
        }
        if let Some(clock) = self.clock {
            self.frame
                .tree
                .flush_diagnostics(clock.frame_epoch, FrameStage::ProjectionAndPresent);
        }
        result.motion_busy |= self.controls.has_timed_controls();
        result
    }
}

fn advance_base(
    controls: &mut BaseRuntime,
    tree: &mut UiTree,
    store: &mut DataStore,
    dt: Duration,
) {
    controls.advance(tree, store, controls.frame_counter().saturating_add(1), dt);
}

fn solve_control_layout(
    controls: &mut BaseRuntime,
    tree: &mut UiTree,
    text: &mut TextLayoutCache,
    input: SurfaceFrameInput,
    mut layout: impl FnMut(SurfaceFrameInput, &mut UiTree, &mut TextLayoutCache),
) {
    layout(input, tree, text);
    controls.sync_layout(tree);
    let mut pass = LayoutPass::new(input.viewport)
        .for_surface(input.render_surface())
        .for_root(input.root, input.root_sizing)
        .with_text(text, input.scale_factor());
    if let Some(mapping) = input.mapping() {
        pass = pass.with_mapping(mapping);
    }
    if tree.needs_layout(&pass) {
        layout(input, tree, text);
        controls.sync_layout(tree);
    }
}

fn elapsed(input: SurfaceFrameInput) -> Duration {
    Duration::try_from_secs_f32(input.delta_seconds).unwrap_or_default()
}
