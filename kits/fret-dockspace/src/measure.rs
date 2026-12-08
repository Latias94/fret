//! Stable title nodes shared by tab measurement and glyph extraction, plus default pane metrics.

use std::collections::HashMap;

use dockspace::{ItemId, LayoutMetrics, LogicalSize, PaneSizing, TabKey, TabMemberInfo};
use fret_core::{
    NodeId, NodeKind, TreeId, UiTree,
    layout::AvailableSpace,
    text::{ResolvedTextStyle, TextLayoutCache},
};
use fret_render::PositionedGlyph;

/// Static [`LayoutMetrics`] applying a uniform [`PaneSizing`] across all panes.
#[derive(Debug, Clone, Copy, Default)]
pub struct StaticMetrics {
    pub pane_sizing: PaneSizing,
}

impl StaticMetrics {
    pub const fn with_min_pane_size(size: LogicalSize) -> Self {
        Self {
            pane_sizing: PaneSizing::from_minimum(size),
        }
    }
}

impl LayoutMetrics for StaticMetrics {
    fn pane_sizing(&self, _item: ItemId) -> PaneSizing {
        self.pane_sizing
    }
}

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

    /// Resolves the display title for a `dockspace` [`TabMemberInfo`].
    pub fn title<'a>(&'a self, member: &'a TabMemberInfo) -> &'a str {
        match member.key {
            TabKey::Item(item) => self.titles.get(&item).map_or("", String::as_str),
            TabKey::Layout(_) => member.layout_title.as_deref().unwrap_or("Layout"),
        }
    }

    /// Retires a permanently removed tab and releases its retained shaping entry.
    pub fn remove(&mut self, text: &mut TextLayoutCache, key: TabKey) {
        if let TabKey::Item(item) = key {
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

    fn resolve_key<'a>(
        &'a mut self,
        key: TabKey,
        fallback_title: &'a str,
    ) -> ((TreeId, NodeId), &'a str) {
        let node = *self.nodes.entry(key).or_insert_with(|| {
            let node = self.tree.spawn(NodeKind::Box, Default::default());
            self.tree.clear_dirty();
            node
        });
        let title = match key {
            TabKey::Item(item) => self
                .titles
                .get(&item)
                .map_or(fallback_title, String::as_str),
            TabKey::Layout(_) => fallback_title,
        };
        ((self.tree.id(), node), title)
    }
}

/// Measures tab labels in logical pixels and reuses the exact same retained shaping entries
/// when extracting positioned glyphs during paint.
#[derive(Debug)]
pub struct TabLabelMeasurer<'a> {
    text: &'a mut TextLayoutCache,
    nodes: &'a mut TabTextNodes,
    style: ResolvedTextStyle<'a>,
    scale: f32,
}

impl<'a> TabLabelMeasurer<'a> {
    pub fn new(
        text: &'a mut TextLayoutCache,
        nodes: &'a mut TabTextNodes,
        style: ResolvedTextStyle<'a>,
        scale: f32,
    ) -> Self {
        Self {
            text,
            nodes,
            style,
            scale,
        }
    }

    /// Returns the max-content title width for `member`, without tab padding or controls.
    pub fn tab_width(&mut self, member: &TabMemberInfo) -> f64 {
        let fallback = member.layout_title.as_deref().unwrap_or("");
        self.key_width(member.key, fallback)
    }

    /// Returns the max-content title width for an arbitrary `TabKey` and fallback title.
    pub fn key_width(&mut self, key: TabKey, fallback_title: &str) -> f64 {
        let (node, title) = self.nodes.resolve_key(key, fallback_title);
        let (width, _) = self.text.measure_intrinsic(
            node,
            title,
            self.style,
            AvailableSpace::MaxContent,
            self.scale,
        );
        f64::from(width)
    }

    /// Reuses the title's shaping entry for paint.
    pub fn glyphs(&mut self, member: &TabMemberInfo) -> &[PositionedGlyph] {
        self.glyphs_with_width(member, None)
    }

    /// Shapes the same title for a constrained allocation, for example to render an ellipsis.
    pub fn glyphs_with_width(
        &mut self,
        member: &TabMemberInfo,
        max_width: Option<f32>,
    ) -> &[PositionedGlyph] {
        let fallback = member.layout_title.as_deref().unwrap_or("");
        self.key_glyphs_with_width(member.key, fallback, max_width)
    }

    /// Shapes glyphs by `TabKey` and fallback title.
    pub fn key_glyphs_with_width(
        &mut self,
        key: TabKey,
        fallback_title: &str,
        max_width: Option<f32>,
    ) -> &[PositionedGlyph] {
        let (node, title) = self.nodes.resolve_key(key, fallback_title);
        self.text
            .shape_glyph_runs(node, title, self.style, max_width, self.scale)
    }
}
