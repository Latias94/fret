//! Hostless frame processing shared by embedded surfaces and headless harnesses.

use fret_core::{
    NodeId, NodeKind, UiTree,
    behaviors::Placement,
    layout::{AvailableSpace, LayoutPass, Size, ViewportMetrics},
    paint::{PaintCache, PaintOverlay, extract_draw_list, extract_draw_list_with_overlay},
    text::{ResolvedTextStyle, TextLayoutCache},
};
use fret_render::{DrawList, UiSurface};

use crate::{BlueprintError, DataStore, patch::MountedBlueprint};

/// Layout and time inputs for one surface frame.
#[derive(Debug, Clone, Copy)]
pub struct SurfaceFrameInput {
    pub root: NodeId,
    pub viewport: ViewportMetrics,
    surface: UiSurface,
    pub delta_seconds: f32,
    pub popup: Option<Placement>,
    pub force_extract: bool,
}

impl SurfaceFrameInput {
    pub fn new(root: NodeId, viewport: ViewportMetrics, scale: f32, delta_seconds: f32) -> Self {
        let [width, height] = viewport.size;
        Self {
            root,
            viewport,
            surface: UiSurface::ScreenOverlay {
                width,
                height,
                scale_factor: scale,
            },
            delta_seconds,
            popup: None,
            force_extract: false,
        }
    }

    /// Matches geometry and glyph density to the actual render surface.
    #[must_use]
    pub fn for_surface(mut self, surface: UiSurface) -> Self {
        self.surface = surface;
        self
    }

    pub fn scale_factor(self) -> f32 {
        self.surface.scale_factor()
    }

    /// Resolves layout without advancing the frame clock or extracting paint.
    pub fn layout(self, tree: &mut UiTree, text: &mut TextLayoutCache) {
        self.layout_with_measure(tree, text, |_, _, _, _, _| Size::ZERO);
    }

    /// Resolves layout using caller-provided intrinsic sizes for non-text leaves.
    pub fn layout_with_measure(
        self,
        tree: &mut UiTree,
        text: &mut TextLayoutCache,
        mut measure: impl FnMut(
            NodeId,
            &NodeKind,
            ResolvedTextStyle<'_>,
            Size<Option<f32>>,
            Size<AvailableSpace>,
        ) -> Size<f32>,
    ) {
        let mut pass = LayoutPass::new(self.viewport)
            .for_surface(self.surface)
            .with_text(text, self.surface.scale_factor())
            .with_measure(&mut measure);
        if let Some(placement) = self.popup {
            pass = pass.for_popup(self.root, placement);
        }
        tree.layout(pass);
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
    pub paint_cache: &'a mut PaintCache,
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
        Ok(self.finish(input, |input, tree, text| {
            input.layout(tree, text);
            None
        }))
    }

    /// Advances time, runs caller layout, then extracts paint with an optional frame-local overlay.
    /// Mark paint dirty when the overlay changes and the draw list would otherwise be reused.
    pub fn finish<'overlay>(
        self,
        input: SurfaceFrameInput,
        layout: impl FnOnce(
            SurfaceFrameInput,
            &mut UiTree,
            &mut TextLayoutCache,
        ) -> Option<&'overlay mut dyn PaintOverlay>,
    ) -> SurfaceFrameResult {
        let motion_busy = self.tree.tick_animations(input.delta_seconds);
        let overlay = layout(input, self.tree, self.text);
        self.tree.reconcile_active_pointer_hover();
        let repainted = input.force_extract
            || self.tree.has_dirty_visuals()
            || self.draw_list.font_scope() != self.text.font_scope();
        if !repainted {
            self.tree.observe_frame(self.draw_list);
        } else if let Some(overlay) = overlay {
            extract_draw_list_with_overlay(
                self.tree,
                input.root,
                self.text,
                self.paint_cache,
                input.surface.scale_factor(),
                self.draw_list,
                overlay,
            );
        } else {
            extract_draw_list(
                self.tree,
                input.root,
                self.text,
                self.paint_cache,
                input.surface.scale_factor(),
                self.draw_list,
            );
        }
        self.tree.clear_dirty();
        SurfaceFrameResult {
            repainted,
            motion_busy,
        }
    }
}
