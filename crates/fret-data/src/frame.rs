//! Hostless frame processing shared by embedded surfaces and headless harnesses.

use fret_core::{
    NodeId, UiTree,
    behaviors::Placement,
    layout::{ViewportMetrics, layout_popup_tree_with_text, layout_tree_with_text},
    paint::extract_draw_list,
    text::TextLayoutCache,
};
use fret_render::DrawList;

use crate::{BlueprintError, DataStore, patch::MountedBlueprint};

/// Layout and time inputs for one surface frame.
#[derive(Debug, Clone, Copy)]
pub struct SurfaceFrameInput {
    pub root: NodeId,
    pub viewport: ViewportMetrics,
    pub scale: f32,
    pub delta_seconds: f32,
    pub popup: Option<Placement>,
    pub force_extract: bool,
}

impl SurfaceFrameInput {
    pub fn new(root: NodeId, viewport: ViewportMetrics, scale: f32, delta_seconds: f32) -> Self {
        Self {
            root,
            viewport,
            scale,
            delta_seconds,
            popup: None,
            force_extract: false,
        }
    }

    /// Resolves layout without advancing the frame clock or extracting paint.
    pub fn layout(self, tree: &mut UiTree, text: &mut TextLayoutCache) {
        if let Some(placement) = self.popup {
            layout_popup_tree_with_text(
                tree,
                self.viewport,
                self.root,
                placement,
                text,
                self.scale,
            );
        } else {
            layout_tree_with_text(tree, self.viewport, text, self.scale);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceFrameResult {
    pub repainted: bool,
    pub motion_busy: bool,
}

/// Borrows the state shared by frames with or without a widget controller.
#[derive(Debug)]
pub struct SurfaceFrame<'a> {
    pub tree: &'a mut UiTree,
    pub store: &'a mut DataStore,
    pub text: &'a mut TextLayoutCache,
    pub draw_list: &'a mut DrawList,
}

impl SurfaceFrame<'_> {
    /// Resolves mounts and runtime bindings while preserving queued actions and mount deltas.
    pub fn flush<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<(), BlueprintError> {
        self.text.prune_removed(self.tree);
        for mount in mounts {
            mount.flush(self.tree, self.store)?;
        }
        self.store.flush(self.tree);
        Ok(())
    }

    /// Flushes bindings, runs controller cleanup, advances time, then lays out and paints.
    pub fn step<'mount>(
        mut self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        prune_controllers: impl FnOnce(&mut UiTree),
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.flush(mounts)?;
        prune_controllers(self.tree);
        let motion_busy = self.tree.tick_animations(input.delta_seconds);
        input.layout(self.tree, self.text);
        let repainted = input.force_extract
            || self.tree.has_dirty_visuals()
            || self.draw_list.font_scope() != self.text.font_scope();
        if repainted {
            extract_draw_list(
                self.tree,
                input.root,
                self.text,
                input.scale,
                self.draw_list,
            );
        } else {
            self.tree.observe_frame(self.draw_list);
        }
        self.tree.clear_dirty();
        Ok(SurfaceFrameResult {
            repainted,
            motion_busy,
        })
    }
}
