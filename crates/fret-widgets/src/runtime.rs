use fret_core::{
    NodeId, NodeKind, UiTree,
    layout::{AvailableSpace, Size},
    paint::PaintOverlay,
    text::{ResolvedTextStyle, TextLayoutCache},
};
use fret_data::{
    BlueprintError, DataStore,
    frame::{SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult},
    patch::{MountDelta, MountedBlueprint},
};

use crate::Widgets;

/// Runs a hostless retained surface frame with the built-in widget controllers.
#[derive(Debug)]
pub struct UiSurfaceRuntime<'a> {
    pub frame: SurfaceFrame<'a>,
    pub widgets: &'a mut Widgets,
}

impl UiSurfaceRuntime<'_> {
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
        self.step_with_layout(input, mounts, |input, tree, text| {
            input.layout(tree, text);
            Some(overlay)
        })
    }

    /// Flushes mounted controls and retained values before layout and paint.
    pub fn step_with_measure<'mount>(
        self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        measure: impl FnMut(
            NodeId,
            &NodeKind,
            ResolvedTextStyle<'_>,
            Size<Option<f32>>,
            Size<AvailableSpace>,
        ) -> Size<f32>,
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.step_with_layout(input, mounts, |input, tree, text| {
            input.layout_with_measure(tree, text, measure);
            None
        })
    }

    fn step_with_layout<'mount, 'overlay>(
        mut self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        layout: impl FnOnce(
            SurfaceFrameInput,
            &mut UiTree,
            &mut TextLayoutCache,
        ) -> Option<&'overlay mut dyn PaintOverlay>,
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        input.publish_metrics(self.frame.tree, self.frame.store);
        self.flush(mounts)?;
        Ok(self.finish(input, layout))
    }

    /// Synchronizes mounts and widget models before an input-frame layout or paint.
    pub fn flush<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<(), BlueprintError> {
        self.flush_mounts(
            mounts,
            None::<fn(&mut UiTree, &DataStore, &MountedBlueprint, &MountDelta)>,
        )
    }

    /// Broadcasts mount changes to an external controller as well as the built-in widgets.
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
        self.widgets.sync_range_focus(tree);
        for mount in mounts {
            mount.flush(tree, store)?;
            let attaches = Widgets::attaches_mount(mount);
            if !attaches && receive.is_none() {
                continue;
            }
            let delta = mount.take_delta(store);
            if attaches {
                self.widgets.sync_mount(tree, store, mount, &delta);
            }
            if let Some(receive) = &mut receive {
                receive(tree, store, mount, &delta);
            }
            if attaches
                && (!delta.spawned.is_empty()
                    || !delta.props_changed.is_empty()
                    || !delta.sessions_reset.is_empty())
            {
                mount.flush(tree, store)?;
                let revealed = mount.take_delta(store);
                self.widgets.sync_mount(tree, store, mount, &revealed);
                if let Some(receive) = &mut receive {
                    receive(tree, store, mount, &revealed);
                }
            }
        }
        store.flush(tree);
        self.widgets.prune(tree);
        self.widgets.sync_store(tree, store);
        Ok(())
    }

    /// Advances time and presents a frame after the caller has flushed its mounts.
    pub fn finish<'overlay>(
        self,
        input: SurfaceFrameInput,
        layout: impl FnOnce(
            SurfaceFrameInput,
            &mut UiTree,
            &mut TextLayoutCache,
        ) -> Option<&'overlay mut dyn PaintOverlay>,
    ) -> SurfaceFrameResult {
        let mut fading = false;
        let mut result = self.frame.finish(input, |input, tree, text| {
            let overlay = layout(input, tree, text);
            tree.reconcile_active_pointer_hover();
            fading = self.widgets.tick_scroll_overlays(tree, input.delta_seconds);
            self.widgets.sync_layout(tree);
            overlay
        });
        result.motion_busy |= fading;
        result
    }
}
