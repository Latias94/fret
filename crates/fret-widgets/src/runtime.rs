use fret_core::{
    NodeId, NodeKind, UiTree,
    layout::{AvailableSpace, Size},
    paint::PaintOverlay,
    text::{ResolvedTextStyle, TextLayoutCache},
};
use fret_data::{
    BlueprintError,
    frame::{SurfaceFrame, SurfaceFrameInput, SurfaceFrameResult},
    patch::MountedBlueprint,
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

    /// Flushes mounted controls and retained values before layout and paint.
    pub fn step_with_measure<'mount>(
        mut self,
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
        self.flush(mounts)?;
        Ok(self.finish(input, |input, tree, text| {
            input.layout_with_measure(tree, text, measure);
            None
        }))
    }

    /// Synchronizes mounts and widget models before an input-frame layout or paint.
    pub fn flush<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<(), BlueprintError> {
        let SurfaceFrame {
            tree, store, text, ..
        } = &mut self.frame;
        text.prune_removed(tree);
        for mount in mounts {
            mount.flush(tree, store)?;
            if Widgets::attaches_mount(mount) {
                let delta = mount.take_delta(store);
                self.widgets.sync_mount(tree, store, mount, &delta);
                if !delta.spawned.is_empty()
                    || !delta.props_changed.is_empty()
                    || !delta.sessions_reset.is_empty()
                {
                    mount.flush(tree, store)?;
                    let revealed = mount.take_delta(store);
                    self.widgets.sync_mount(tree, store, mount, &revealed);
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
        self.frame.finish(input, |input, tree, text| {
            let overlay = layout(input, tree, text);
            self.widgets.sync_layout(tree);
            overlay
        })
    }
}
