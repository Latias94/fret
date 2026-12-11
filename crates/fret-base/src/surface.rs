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
    patch::{InstanceId, MountDelta, MountedBlueprint},
};
use smallvec::SmallVec;

use crate::{BaseRuntime, runtime::value_outputs::BasePublication};

/// Runs a hostless retained surface frame with Base controls.
#[derive(Debug)]
pub struct UiSurfaceRuntime<'a> {
    /// Borrowed tree, data store, and text and paint resources for this frame.
    pub frame: SurfaceFrame<'a>,
    /// Controller runtime associated with the frame's tree and store.
    pub controls: &'a mut BaseRuntime,
    advanced: bool,
    metrics: Option<SurfaceFrameInput>,
    clock: Option<FrameClockSample>,
    publish_on_flush: bool,
    published: Option<PublishedBatch>,
}

impl<'a> UiSurfaceRuntime<'a> {
    /// Borrows the surface frame and its controllers for one frame of work.
    pub fn new(frame: SurfaceFrame<'a>, controls: &'a mut BaseRuntime) -> Self {
        Self {
            frame,
            controls,
            advanced: false,
            metrics: None,
            clock: None,
            publish_on_flush: false,
            published: None,
        }
    }

    /// Supplies a clock sample shared by every projection of this tree frame.
    pub fn with_clock(mut self, clock: FrameClockSample) -> Self {
        self.frame.tree.sample_frame_time(clock.monotonic_ns);
        self.clock = Some(clock);
        self
    }

    /// Stages updated dimensions with the next mount publication.
    pub fn set_frame_metrics(&mut self, input: SurfaceFrameInput) {
        self.clock = self.clock.or(input.clock());
        if let Some(clock) = self.clock {
            self.frame.tree.sample_frame_time(clock.monotonic_ns);
        }
        self.metrics = Some(input);
    }

    /// Advances the control clock once for this frame. Call before `flush` when
    /// driving a split frame so timed writes are visible to mounted bindings.
    pub fn advance(&mut self, dt: Duration) {
        if self.advanced {
            return;
        }
        if let Some(clock) = self.clock {
            if let Some(input) = self.metrics {
                input.with_clock(clock).catch_up_motion(self.frame.tree);
            } else {
                self.frame.tree.catch_up_frame_step(clock);
            }
            self.controls
                .advance_for_frame(self.frame.tree, self.frame.store, clock);
        } else if self
            .metrics
            .and_then(SurfaceFrameInput::frame_epoch)
            .is_none_or(|epoch| {
                self.controls
                    .accept_frame_epoch(self.frame.tree.id(), epoch)
            })
        {
            advance_base(self.controls, self.frame.tree, self.frame.store, dt);
        }
        self.advanced = true;
    }

    /// Advances controls, flushes the supplied mounts, then lays out and paints the surface.
    ///
    /// Custom intrinsic measurement uses [`Self::step_with_measure`].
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
        self.frame.tree.admit_anim_frame_requests(input.root);
        self.set_frame_metrics(input);
        self.advance(elapsed(input));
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
        self.flush_with_mount_deltas(mounts, |_, _, _, _| {})
    }

    /// Broadcasts tracked, nonempty mount changes to an external controller before layout.
    /// A mount whose root was removed also delivers its final delta.
    pub fn flush_with_mount_deltas<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<(), BlueprintError> {
        self.flush_tracking_publication(mounts, receive, None)
    }

    /// Joins a mount owned by an independently dispatched controller to this publication.
    #[doc(hidden)]
    pub fn flush_with_controller_mount<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        (mount, controls): (&'mount mut MountedBlueprint, &mut BaseRuntime),
    ) -> Result<(), BlueprintError> {
        let instance = mount.root_instance();
        self.flush_tracking_publication(
            mounts.into_iter().chain(Some(mount)),
            |_, _, _, _| {},
            Some((instance, controls)),
        )
    }

    fn flush_tracking_publication<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
        additional: Option<(InstanceId, &mut BaseRuntime)>,
    ) -> Result<(), BlueprintError> {
        let batch = self.flush_mounts(
            mounts,
            receive,
            self.publish_on_flush,
            additional,
            FrameStage::Publication,
        )?;
        if self.publish_on_flush {
            let mut batch = batch;
            if let Some(previous) = self.published.take() {
                let mut actions = previous.actions;
                actions.append(&mut batch.actions);
                batch.actions = actions;
                let mut confirmations = previous.confirmations;
                confirmations.append(&mut batch.confirmations);
                batch.confirmations = confirmations;
                let mut settlements = previous.settlements;
                settlements.append(&mut batch.settlements);
                batch.settlements = settlements;
            }
            self.published = Some(batch);
        }
        Ok(())
    }

    /// Publishes pending authored edits and returns their host effects after commit.
    pub fn publish<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<PublishedBatch, BlueprintError> {
        self.flush_mounts(mounts, receive, true, None, FrameStage::Publication)
    }

    /// Publishes actions with a mount and its independently dispatched controller.
    #[doc(hidden)]
    pub fn publish_with_controller_mount<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        (mount, controls): (&'mount mut MountedBlueprint, &mut BaseRuntime),
    ) -> Result<PublishedBatch, BlueprintError> {
        let instance = mount.root_instance();
        self.flush_mounts(
            mounts.into_iter().chain(Some(mount)),
            |_, _, _, _| {},
            true,
            Some((instance, controls)),
            FrameStage::Publication,
        )
    }

    /// Captures publication effects through a host's existing mount flush hook.
    #[doc(hidden)]
    pub fn capture_publication(&mut self) {
        self.publish_on_flush = true;
    }

    #[doc(hidden)]
    pub fn take_publication(&mut self) -> Option<PublishedBatch> {
        self.published.take()
    }

    /// Refreshes bindings, virtual rows, and hit geometry before dispatching input.
    pub fn refresh_for_input<'mount>(
        &mut self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<(), BlueprintError> {
        self.set_frame_metrics(input);
        if let Some(clock) = self.clock {
            self.controls
                .sample_timer_time(self.frame.tree, clock.monotonic_ns);
        }
        self.flush_mounts(
            mounts,
            |_, _, _, _| {},
            false,
            None,
            FrameStage::InputArbitration,
        )?;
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
        mut layout: impl FnMut(SurfaceFrameInput, &mut UiTree, &mut TextLayoutCache),
    ) {
        self.refresh_input_state();
        let mut layout = |input, tree: &mut UiTree, text: &mut TextLayoutCache| {
            solve_control_layout(self.controls, tree, text, input, &mut layout);
        };
        layout(input, self.frame.tree, self.frame.text);
        self.frame.settle_container_metrics(input, layout);
        self.frame.tree.reconcile_active_pointer_hover();
    }

    fn flush_mounts<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
        publish_actions: bool,
        additional: Option<(InstanceId, &mut BaseRuntime)>,
        stage: FrameStage,
    ) -> Result<PublishedBatch, BlueprintError> {
        self.controls
            .check_owner(self.frame.tree, self.frame.store)?;
        if let Some((_, controls)) = &additional {
            controls.check_owner(self.frame.tree, self.frame.store)?;
        }
        if stage == FrameStage::Publication && self.clock.is_some() {
            self.advance(Duration::ZERO);
            let _ = self.frame.tree.resolve_keymap_deadlines();
        }
        let epoch = self
            .clock
            .map(|clock| clock.frame_epoch)
            .or_else(|| self.metrics.and_then(SurfaceFrameInput::frame_epoch));
        let SurfaceFrame {
            tree, store, text, ..
        } = &mut self.frame;
        let mut mounts: SmallVec<[_; 4]> = mounts.into_iter().collect();
        let mut publication = BasePublication::new(self.controls).with_additional(additional);
        let batch = store.publish_mounts_with(
            tree,
            mounts.iter_mut().map(|mount| &mut **mount),
            self.metrics,
            publish_actions,
            &mut publication,
        );
        if stage == FrameStage::Publication
            && let Some(epoch) = epoch
        {
            tree.flush_diagnostics(epoch, stage);
        }
        let batch = batch?;
        self.metrics = None;
        publication.finish_flush(tree, store, mounts.iter().map(|mount| &**mount), receive);
        text.prune_removed(tree);
        Ok(batch)
    }

    /// Presents a frame after the caller has advanced and flushed its mounts.
    /// In a split frame, admit redraw requests before publication.
    /// Supply a clock or call [`Self::advance`] before flushing in a split frame.
    /// Use [`Self::finish_with_context`] to reuse custom measurement on layout corrections.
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
        context: T,
        mut layout: impl FnMut(&mut T, SurfaceFrameInput, &mut UiTree, &mut TextLayoutCache),
        overlay: impl FnOnce(T) -> Option<&'overlay mut dyn PaintOverlay>,
    ) -> SurfaceFrameResult {
        if let Some(clock) = self.clock.or(input.clock()) {
            self.clock = Some(clock);
            input = input.with_clock(clock);
            self.metrics = self.metrics.or(Some(input));
            self.advance(Duration::ZERO);
        }
        self.refresh_input_state();
        let controls = self.controls;
        SurfaceFrame {
            tree: self.frame.tree,
            store: self.frame.store,
            text: self.frame.text,
            paint_cache: self.frame.paint_cache,
            draw_list: self.frame.draw_list,
        }
        .finish_with_context(
            input,
            context,
            |context, input, tree, text| {
                solve_control_layout(controls, tree, text, input, |input, tree, text| {
                    layout(context, input, tree, text);
                });
                if controls.tree_view_layout_changed(tree) {
                    tree.request_anim_frame(input.root);
                }
            },
            overlay,
        )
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
    tree.with_deferred_pointer_hover(|tree| {
        layout(input, tree, text);
        controls.sync_control_geometry(tree, Some(text));
    });
    controls.sync_control_hover_after_layout(tree);
    let mut pass = LayoutPass::new(input.viewport)
        .for_surface(input.render_surface())
        .for_root(input.root, input.root_sizing)
        .with_text(text, input.scale_factor());
    if let Some(mapping) = input.mapping() {
        pass = pass.with_mapping(mapping);
    }
    if tree.needs_layout(&pass) {
        tree.with_deferred_pointer_hover(|tree| {
            layout(input, tree, text);
            controls.sync_control_geometry(tree, Some(text));
        });
        controls.sync_control_hover_after_layout(tree);
    }
}

fn elapsed(input: SurfaceFrameInput) -> Duration {
    Duration::try_from_secs_f32(input.delta_seconds).unwrap_or_default()
}
