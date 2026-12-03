use std::time::Duration;

use fret_core::{
    NodeId, NodeKind, UiTree,
    layout::{AvailableSpace, LayoutPass, Size},
    paint::PaintOverlay,
    text::{ResolvedTextStyle, TextLayoutCache},
};
use fret_data::{
    BlueprintError, DataStore,
    frame::{SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult},
    patch::{MountDelta, MountedBlueprint},
};

use crate::BaseRuntime;

/// Runs a hostless retained surface frame with Base controls.
#[derive(Debug)]
pub struct UiSurfaceRuntime<'a> {
    pub frame: SurfaceFrame<'a>,
    pub controls: &'a mut BaseRuntime,
    advanced: bool,
}

impl<'a> UiSurfaceRuntime<'a> {
    pub fn new(frame: SurfaceFrame<'a>, controls: &'a mut BaseRuntime) -> Self {
        Self {
            frame,
            controls,
            advanced: false,
        }
    }

    /// Advances the control clock once for this frame. Call before `flush` when
    /// driving a split frame so timed writes are visible to mounted bindings.
    pub fn advance(&mut self, dt: Duration) {
        if !self.advanced {
            self.controls.advance(
                self.frame.tree,
                self.frame.store,
                self.controls.frame_counter().saturating_add(1),
                dt,
            );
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
        input.publish_metrics(self.frame.tree, self.frame.store);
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
        self.flush_mounts(
            mounts,
            None::<fn(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta)>,
        )
    }

    /// Broadcasts tracked, nonempty mount changes to an external controller before layout.
    /// A mount whose root was removed also delivers its final delta.
    pub fn flush_with_mount_deltas<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        receive: impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta),
    ) -> Result<(), BlueprintError> {
        self.flush_mounts(mounts, Some(receive))
    }

    fn flush_mounts<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        mut receive: Option<impl FnMut(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta)>,
    ) -> Result<(), BlueprintError> {
        let SurfaceFrame {
            tree, store, text, ..
        } = &mut self.frame;
        text.prune_removed(tree);
        // Keep the usual single-mount frame allocation-free.
        let mut mounts = mounts.into_iter();
        let mut first = mounts.next();
        let mut remaining: Vec<_> = mounts.collect();
        let mut report =
            |tree: &mut UiTree, store: &DataStore, mount: &MountedBlueprint, delta: &MountDelta| {
                if let Some(receive) = &mut receive {
                    receive(tree, store, mount, delta);
                }
            };
        for mount in first.iter_mut().chain(&mut remaining) {
            self.controls
                .flush_with_mount_deltas(tree, store, mount, &mut report)?;
        }
        store.flush(tree);
        // Shared bindings and later mounts can affect mounts already visited.
        for mount in first.into_iter().chain(remaining) {
            let delta = crate::runtime::retire_missing_mount(tree, store, mount)
                .unwrap_or_else(|| mount.take_delta(store));
            let has_delta = delta != MountDelta::default();
            if has_delta || mount.root() == NodeId::default() {
                self.controls.reconcile(tree, store, mount, &delta);
            }
            if has_delta {
                report(tree, store, mount, &delta);
            }
        }
        text.prune_removed(tree);
        Ok(())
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
        input: SurfaceFrameInput,
        mut context: T,
        mut layout: impl FnMut(&mut T, SurfaceFrameInput, &mut UiTree, &mut TextLayoutCache),
        overlay: impl FnOnce(T) -> Option<&'overlay mut dyn PaintOverlay>,
    ) -> SurfaceFrameResult {
        self.advance(elapsed(input));
        self.controls.settle_logical_focus(self.frame.tree);
        self.controls
            .sync_tree_view_layout(self.frame.tree, self.frame.store);
        let mut result = self.frame.finish(input, |input, tree, text| {
            layout(&mut context, input, tree, text);
            self.controls.sync_layout(tree);
            let mut pass = LayoutPass::new(input.viewport)
                .for_surface(input.render_surface())
                .for_root(input.root, input.root_sizing)
                .with_text(text, input.scale_factor());
            if let Some(mapping) = input.mapping() {
                pass = pass.with_mapping(mapping);
            }
            if tree.needs_layout(&pass) {
                layout(&mut context, input, tree, text);
                self.controls.sync_layout(tree);
            }
            if self.controls.tree_view_layout_changed(tree) {
                tree.request_anim_frame(input.root);
            }
            overlay(context)
        });
        result.motion_busy |= self.controls.has_timed_controls();
        result
    }
}

fn elapsed(input: SurfaceFrameInput) -> Duration {
    Duration::try_from_secs_f32(input.delta_seconds).unwrap_or_default()
}
