//! Hostless frame processing shared by embedded surfaces and headless harnesses.

use fret_core::{
    ChangeReason, EditMode, EditPhase, NodeId, NodeKind, SurfaceMapping, TransactionId, UiAction,
    UiTree,
    layout::{AvailableSpace, LayoutPass, RootSizing, Size, ViewportMetrics},
    paint::{PaintCache, PaintOverlay, extract_draw_list, extract_draw_list_with_overlay},
    text::{ResolvedTextStyle, TextLayoutCache},
};
use fret_render::{DrawList, UiSurface};

use crate::{
    BlueprintError, DataStore, SurfaceEnvironment,
    patch::{MountedBlueprint, PublicationStage, PublishBatchId},
};

/// Actions ready for host delivery after a successful atomic publication.
#[derive(Debug)]
pub struct PublishedBatch {
    pub id: PublishBatchId,
    pub actions: Vec<PublishedAction>,
}

impl PublishedBatch {
    pub const fn stage(&self) -> PublicationStage {
        PublicationStage::PostPublishHostEffects
    }

    pub fn into_actions(self) -> impl Iterator<Item = UiAction> {
        self.actions.into_iter().map(|action| action.action)
    }
}

/// An edit carried by a controller's authored event, independent of its authored payload.
#[derive(Debug, Clone, PartialEq)]
pub struct AuthoredEdit {
    pub mode: EditMode,
    pub phase: EditPhase,
    pub reason: ChangeReason,
    pub tx: TransactionId,
}

/// An action and the authored event edit that caused it, when present.
#[derive(Debug, Clone, PartialEq)]
pub struct PublishedAction {
    pub action: UiAction,
    pub edit: Option<AuthoredEdit>,
}

/// Layout and time inputs for one surface frame.
#[derive(Debug, Clone, Copy)]
pub struct SurfaceFrameInput {
    pub root: NodeId,
    pub viewport: ViewportMetrics,
    surface: UiSurface,
    mapping: Option<SurfaceMapping>,
    frame_epoch: Option<u64>,
    pub delta_seconds: f32,
    pub root_sizing: RootSizing,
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
            mapping: None,
            frame_epoch: None,
            delta_seconds,
            root_sizing: RootSizing::Surface,
            force_extract: false,
        }
    }

    /// Identifies a logical frame shared by several presenting roots in one tree.
    /// Pass the same epoch to each root and advance it on each new frame. Without an
    /// explicit epoch, each surface step advances its tree, suitable for a single root.
    #[must_use]
    pub fn with_frame_epoch(mut self, epoch: u64) -> Self {
        self.frame_epoch = Some(epoch);
        self
    }

    /// Matches geometry and glyph density to the actual render surface.
    #[must_use]
    pub fn for_surface(mut self, surface: UiSurface) -> Self {
        self.surface = surface;
        self.mapping = None;
        self
    }

    /// Uses one mapping for the input extent, draw stream and target.
    #[must_use]
    pub fn with_mapping(mut self, mapping: SurfaceMapping) -> Self {
        let root_font_size = self.viewport.root_font_size;
        self.viewport = mapping.into();
        self.viewport.root_font_size = root_font_size;
        self.surface = mapping.render_surface();
        self.mapping = Some(mapping);
        self
    }

    pub fn mapping(self) -> Option<SurfaceMapping> {
        self.mapping
    }

    pub fn render_surface(self) -> UiSurface {
        self.surface
    }

    pub fn scale_factor(self) -> f32 {
        self.surface.scale_factor()
    }

    /// Publishes layout dimensions before flushing surface bindings.
    pub fn publish_metrics(self, tree: &UiTree, store: &mut DataStore) {
        let (dpi, scale) = if let Some(mapping) = self.mapping {
            (mapping.dpi(), mapping.scale())
        } else if matches!(self.surface, UiSurface::WorldSpace3D { .. }) {
            (1.0, 1.0)
        } else {
            (self.scale_factor(), self.scale_factor())
        };
        store.set_surface_metrics(
            tree,
            self.root,
            SurfaceEnvironment::new(self.viewport, dpi, scale),
        );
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
            .for_root(self.root, self.root_sizing)
            .with_text(text, self.surface.scale_factor())
            .with_measure(&mut measure);
        if let Some(mapping) = self.mapping {
            pass = pass.with_mapping(mapping);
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
        self.store.flush_mounts(self.tree, mounts)?;
        Ok(())
    }

    /// Publishes queued edits and mounts. The caller can deliver the returned actions to the host.
    pub fn publish<'mount>(
        &mut self,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
    ) -> Result<PublishedBatch, BlueprintError> {
        self.text.prune_removed(self.tree);
        self.store.publish_frame(self.tree, mounts)
    }

    /// Flushes bindings, runs controller cleanup, advances time, then lays out and paints.
    pub fn step<'mount>(
        self,
        input: SurfaceFrameInput,
        mounts: impl IntoIterator<Item = &'mount mut MountedBlueprint>,
        prune_controllers: impl FnOnce(&mut UiTree),
    ) -> Result<SurfaceFrameResult, BlueprintError> {
        self.text.prune_removed(self.tree);
        self.store
            .publish_mount_group(self.tree, mounts, Some(input), false)?;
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
        let motion_busy =
            self.store
                .advance_frame(self.tree, input.frame_epoch, input.delta_seconds);
        let overlay = layout(input, self.tree, self.text);
        self.store.sync_material_paint(self.tree);
        self.tree.reconcile_active_pointer_hover();
        let repainted = input.force_extract
            || self.tree.has_dirty_surface_visuals(input.root)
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
        self.tree.clear_surface_visuals(input.root);
        self.tree.clear_dirty();
        SurfaceFrameResult {
            repainted,
            // Initial placement can start an entrance after the animation tick.
            motion_busy: motion_busy || self.tree.has_active_animations(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::NodeStyle;

    #[test]
    fn geometry_refresh_and_shared_surface_epochs_advance_time_once() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut text = TextLayoutCache::new();
        let mut paint_cache = PaintCache::default();
        let mut draw_list = DrawList::default();
        let roots = [(); 2].map(|_| tree.spawn(NodeKind::Box, NodeStyle::default()));
        let viewport = ViewportMetrics::new([120.0, 80.0]);
        let initial_time = tree.motion_time();
        for (index, root) in roots.into_iter().enumerate() {
            let input = SurfaceFrameInput::new(root, viewport, 1.0, 0.125).with_frame_epoch(1);
            let before = tree.motion_time();
            let mut frame = SurfaceFrame {
                tree: &mut tree,
                store: &mut store,
                text: &mut text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw_list,
            };
            frame.flush(std::iter::empty()).unwrap();
            input.layout(frame.tree, frame.text);
            assert_eq!(frame.tree.motion_time(), before);
            frame.step(input, std::iter::empty(), |_| {}).unwrap();
            assert_eq!(
                (tree.motion_time() - initial_time).as_millis(),
                125,
                "surface {index}"
            );
        }
        SurfaceFrame {
            tree: &mut tree,
            store: &mut store,
            text: &mut text,
            paint_cache: &mut paint_cache,
            draw_list: &mut draw_list,
        }
        .step(
            SurfaceFrameInput::new(roots[0], viewport, 1.0, 0.125).with_frame_epoch(2),
            std::iter::empty(),
            |_| {},
        )
        .unwrap();
        assert_eq!((tree.motion_time() - initial_time).as_millis(), 250);
    }
}
