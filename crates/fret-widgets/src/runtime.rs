use fret_core::UiTree;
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
        self.widgets.prune(self.frame.tree);
        self.frame
            .step(input, mounts, |tree: &mut UiTree| self.widgets.prune(tree))
    }
}
