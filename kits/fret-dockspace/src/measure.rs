//! Stable title nodes shared by tab measurement and glyph extraction.

use std::collections::HashMap;

use dockspace::{
    geometry::{LogicalRect, PaneSizing},
    host::{SurfaceMeasurer, SurfaceMetrics},
    model::{ItemId, SurfaceId, TabKey, TabLabel},
    policy::TabBarVisibility,
    runtime::paint::{DockspaceVisualId, SurfaceMeasurementAnswer, TabStripMetrics},
};
use fret_core::{
    NodeId, NodeKind, TreeId, UiTree,
    layout::AvailableSpace,
    text::{ResolvedTextStyle, TextLayoutCache},
};
use fret_render::PositionedGlyph;

/// Retain one registry for a dockspace layout across frames, including hidden tabs.
/// A private tree keeps title cache keys separate from application nodes.
#[derive(Debug, Default)]
pub struct TabTextNodes {
    tree: UiTree,
    nodes: HashMap<TabKey, NodeId>,
    titles: HashMap<ItemId, String>,
}

impl TabTextNodes {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or updates the text of an application tab. Missing item titles are empty.
    pub fn set_title(&mut self, item: ItemId, title: impl AsRef<str>) {
        let entry = self.titles.entry(item).or_default();
        let title = title.as_ref();
        if title != entry {
            title.clone_into(entry);
        }
    }

    /// Retires a permanently removed tab and releases its retained shaping entry.
    pub fn remove(&mut self, text: &mut TextLayoutCache, key: TabKey) {
        if let Some(item) = key.item() {
            self.titles.remove(&item);
        }
        if let Some(node) = self.nodes.remove(&key) {
            text.remove((self.tree.id(), node));
            let _ = self.tree.remove_subtree(node);
        }
    }

    /// Releases all tab nodes when replacing the entire layout or text registry.
    pub fn clear(&mut self, text: &mut TextLayoutCache) {
        let tree = self.tree.id();
        for node in self.nodes.values() {
            text.remove((tree, *node));
        }
        *self = Self::default();
    }

    fn label<'label>(
        &'label mut self,
        key: TabKey,
        label: TabLabel<'label>,
    ) -> ((TreeId, NodeId), &'label str) {
        let node = *self.nodes.entry(key).or_insert_with(|| {
            let node = self.tree.spawn(NodeKind::Box, Default::default());
            self.tree.clear_dirty();
            node
        });
        let title = match label {
            TabLabel::Item(item) => self.titles.get(&item).map_or("", String::as_str),
            TabLabel::Layout { title } => title,
        };
        ((self.tree.id(), node), title)
    }
}

/// Measures tab content in logical pixels. `SurfaceMetrics` supplies pane and chrome sizing.
/// `TextLayoutCache` invalidates the stable node's entry on title, shaping style, font database
/// revision, and raster-scale changes.
#[derive(Debug)]
pub struct FretSurfaceMeasurer<'a> {
    text: &'a mut TextLayoutCache,
    nodes: &'a mut TabTextNodes,
    style: ResolvedTextStyle<'a>,
    scale: f32,
    metrics: SurfaceMetrics,
}

impl<'a> FretSurfaceMeasurer<'a> {
    pub fn new(
        text: &'a mut TextLayoutCache,
        nodes: &'a mut TabTextNodes,
        style: ResolvedTextStyle<'a>,
        scale: f32,
        metrics: SurfaceMetrics,
    ) -> Self {
        Self {
            text,
            nodes,
            style,
            scale,
            metrics,
        }
    }

    /// Returns the max-content title width, without tab padding or controls.
    pub fn tab_width(&mut self, key: TabKey, label: TabLabel<'_>) -> f64 {
        let (node, title) = self.nodes.label(key, label);
        let (width, _) = self.text.measure_intrinsic(
            node,
            title,
            self.style,
            AvailableSpace::MaxContent,
            self.scale,
        );
        f64::from(width)
    }

    /// Reuses the title's shaping entry for paint. Positions are relative to the text origin;
    /// the painter applies the displayed tab's text bounds and visible clip.
    pub fn glyphs(&mut self, key: TabKey, label: TabLabel<'_>) -> &[PositionedGlyph] {
        self.glyphs_with_width(key, label, None)
    }

    /// Shapes the same title for a constrained allocation, for example to render an ellipsis.
    pub fn glyphs_with_width(
        &mut self,
        key: TabKey,
        label: TabLabel<'_>,
        max_width: Option<f32>,
    ) -> &[PositionedGlyph] {
        let (node, title) = self.nodes.label(key, label);
        self.text
            .shape_glyph_runs(node, title, self.style, max_width, self.scale)
    }
}

impl SurfaceMeasurer for FretSurfaceMeasurer<'_> {
    fn dock_bounds(&mut self, _surface: SurfaceId) -> LogicalRect {
        self.metrics.bounds()
    }

    fn popup_bounds(&mut self, _surface: SurfaceId) -> LogicalRect {
        self.metrics.popup_bounds()
    }

    fn pane_sizing(&mut self, visual: DockspaceVisualId, item: Option<ItemId>) -> PaneSizing {
        self.metrics.pane_sizing(visual, item)
    }

    fn tab_intrinsic(
        &mut self,
        _visual: DockspaceVisualId,
        _bar: DockspaceVisualId,
        key: TabKey,
        label: TabLabel<'_>,
    ) -> SurfaceMeasurementAnswer {
        SurfaceMeasurementAnswer::TabIntrinsic(self.tab_width(key, label))
    }

    fn tab_strip(
        &mut self,
        visual: DockspaceVisualId,
        visibility: TabBarVisibility,
    ) -> TabStripMetrics {
        self.metrics.tab_strip(visual, visibility)
    }
}
