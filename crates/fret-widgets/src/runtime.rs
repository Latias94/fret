use fret_core::{
    NodeId, NodeKind, UiTree,
    layout::{AvailableSpace, Size},
    text::ResolvedTextStyle,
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
        mut self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.widgets.prune(self.frame.tree);
        self.frame.flush(mounts)?;
        self.widgets.prune(self.frame.tree);
        Ok(self.finish(input, |_, _, _, _, _| Size::ZERO))
    }

    /// Advances time and presents a frame after the caller has flushed its mounts.
    pub fn finish(
        self,
        input: SurfaceFrameInput,
        measure: impl FnMut(
            NodeId,
            &NodeKind,
            ResolvedTextStyle<'_>,
            Size<Option<f32>>,
            Size<AvailableSpace>,
        ) -> Size<f32>,
    ) -> SurfaceFrameResult {
        self.frame.finish(input, measure, |tree: &mut UiTree| {
            self.widgets.sync_layout(tree)
        })
    }
}
