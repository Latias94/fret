//! Extracts surface-local paint commands from retained nodes and cached text layout.

use std::{cmp::Reverse, ops::Range};

use fret_render::DrawCmd::{PopClip, PopLayer, PopTransform, PushClip, PushLayer};
use fret_render::{
    Affine2d, BlendMode, BorderColors, BorderWidths, BoxShadow, ClipBox, ClipShape, Color, Corners,
    DamageRegion, DrawCmd, DrawList, Icon, Isolation, QuadDecoration, QuadDecorationView,
    QuadPaint, Rect, SnapMode, TexturePaint,
};
use rustc_hash::FxHashMap;
use smallvec::{SmallVec, smallvec};

use crate::behaviors::{Layer, LayerKind};
use crate::semantics::SemanticsFlags;
use crate::spatial::{
    PixelGrid, ProjectedBox, ProjectionDomain, ProjectionSpace, TransformSpace, snap_world,
};
use crate::text::TextLayoutCache;
use crate::tree::{TreeId, style::VisualStyle};
use crate::{NodeId, NodeKind, PseudoState, SurfaceMapping, UiTree};

mod damage;
mod focus_ring;
mod isolation;
mod sprites;
mod stats;
mod subtree_cache;
mod text_runs;
mod verify;
use damage::{PaintDamage, PaintKey};
use focus_ring::FocusClip;
use isolation::Footprints;
pub(crate) use sprites::AtlasSpritePaint;
pub use stats::{
    FullDamageReason, PaintDamagePath, PaintExtractionStats, ScrollPaintFallback, ScrollPaintPath,
    SubtreeMissReason,
};
use subtree_cache::{
    Capture, FrameInputs, InheritedPaint, Outcome, ProbeContext, RichCache, Stamp, SubtreeCache,
    supports_rich,
};
pub use text_runs::{TextGlyphRun, inspect_text_runs};
use verify::Verifier;

type TextPaintSpans = Vec<(NodeId, Range<usize>)>;

#[derive(Default)]
struct ExtractionHooks<'a> {
    overlay: Option<&'a mut dyn PaintOverlay>,
    text_spans: Option<&'a mut TextPaintSpans>,
    scroll_paint: Option<&'a mut ScrollPaint>,
    scroll_anchors: &'a [ScrollGroup],
}

impl ExtractionHooks<'_> {
    fn text_start(&self, out: &DrawList) -> Option<(usize, usize)> {
        self.text_spans
            .is_some()
            .then(|| (out.commands().len(), out.glyphs().len()))
    }

    fn record_text(&mut self, node: NodeId, start: Option<(usize, usize)>, out: &DrawList) {
        if let Some((spans, (command, glyph))) = self.text_spans.as_deref_mut().zip(start)
            && out.glyphs().len() > glyph
        {
            spans.push((node, command..out.commands().len()));
        }
    }
}

#[derive(Debug)]
enum Visit {
    Node(NodeId, (i32, usize)),
    Exit(usize),
}

/// Reusable paint extraction state owned by the caller.
///
/// Keep it across frames alongside the draw list and text cache. Paint orders are
/// retained separately for each tree and root, and refreshed when their tree's
/// paint order revision changes.
#[derive(Debug, Default)]
pub struct PaintCache {
    orders: FxHashMap<(TreeId, NodeId), PaintOrder>,
    removals: FxHashMap<TreeId, crate::RemovalCursor>,
    previews: PreviewCache,
    stack: Vec<Visit>,
    scopes: Vec<PaintScope>,
    focus_clips: Vec<FocusClip>,
    footprints: Footprints,
    damage: Option<Box<PaintDamage>>,
    scroll: Option<Box<ScrollPaint>>,
    last_stats: PaintExtractionStats,
    verifier: Option<Box<Verifier>>,
    bypass_subtrees: bool,
}

impl PaintCache {
    /// Creates an empty reusable paint cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns attribution for the last extraction (including offset-only scroll frames).
    pub fn last_stats(&self) -> PaintExtractionStats {
        self.last_stats
    }

    /// Checks the emitted stream and damage against an independent, uncached extraction.
    /// This diagnostic deliberately allocates and does not invoke caller overlays twice.
    pub fn set_verify_cache(&mut self, enabled: bool) {
        if enabled {
            self.verifier.get_or_insert_with(Box::default);
        } else {
            self.verifier = None;
        }
    }

    fn prune_removed(&mut self, tree: &UiTree, requested: NodeId) {
        let owner = tree.id();
        if let Some(cursor) = self.removals.get_mut(&owner) {
            if let Ok(removed) = tree.drain_removals(cursor) {
                for node in removed.filter(|&node| node != requested) {
                    let key = (owner, node);
                    self.orders.remove(&key);
                    if let Some(damage) = &mut self.damage {
                        damage.forget_surface(key);
                    }
                }
            } else {
                // Preserve the requested root's old damage even if it has retired.
                self.retain_surfaces(|(id, node)| {
                    id != owner || node == requested || tree.kind(node).is_some()
                });
            }
        } else {
            let before = self.removals.len();
            self.removals.retain(|_, cursor| cursor.is_live());
            if self.removals.len() != before {
                let removals = &self.removals;
                self.orders.retain(|(id, _), _| removals.contains_key(id));
                if let Some(damage) = &mut self.damage {
                    damage.retain_surfaces(|(id, _)| removals.contains_key(&id));
                }
            }
            self.removals.insert(owner, tree.removal_cursor());
        }
    }

    fn retain_surfaces(&mut self, keep: impl Fn((TreeId, NodeId)) -> bool) {
        self.orders.retain(|&key, _| keep(key));
        if let Some(damage) = &mut self.damage {
            damage.retain_surfaces(keep);
        }
    }

    fn verify_scroll(
        &mut self,
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        surface: fret_render::UiSurface,
        list: &DrawList,
        scroll: &ScrollPaint,
    ) {
        if let Some(verify) = &mut self.verifier {
            verify.check_scroll(tree, root, text, surface, list, scroll);
        }
    }

    /// Enables damage tracking for subsequent extractions. Each tree and root starts with
    /// [`DamageRegion::FULL`] on its first extraction.
    pub fn enable_damage_tracking(&mut self) {
        self.damage.get_or_insert_with(Box::default);
    }

    /// Returns the last extraction's damage in the draw list's surface-local logical pixels.
    /// Returns [`DamageRegion::FULL`] until an extraction is tracked. Callers that reuse a draw
    /// list between extractions use [`DamageRegion::EMPTY`] for that frame. Callers account for
    /// target recreation and changes outside the list, such as new pixels under a texture ID.
    pub fn damage_region(&self) -> DamageRegion {
        self.damage
            .as_ref()
            .map_or(DamageRegion::FULL, |state| state.region())
    }
}

const SCROLL_OVERSCAN: f32 = 256.0;

/// The host's invalidation for a scroll-aware paint frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollPaintUpdate {
    /// The scene, paint resources or layout may have changed.
    Rebuild,
    /// Only the visual scroll offsets changed since the preceding extraction.
    /// Include layout, virtual-window changes, paint animations, hover and host paint
    /// invalidations in `Rebuild`, even when they occurred during a scroll gesture.
    OffsetsOnly,
}

/// The selected draw stream for this frame. Pass the fields of `Scroll` to the
/// renderer's scroll-aware prepare entry point. `Visible` is an ordinary draw list
/// and supports all shared render backends and compositing features.
#[derive(Debug, Clone, Copy)]
pub enum ScrollDrawList<'a> {
    /// Ordinary visible draw stream for the current scroll offsets.
    Visible(&'a DrawList),
    /// Scroll-aware stream with overscanned content and separate current transforms.
    Scroll {
        /// Draw stream with command slots for the current scroll translations.
        list: &'a DrawList,
        /// Command indices of scroll transforms and their current logical translations.
        offsets: &'a [(usize, [f32; 2])],
    },
}

#[derive(Debug, Default)]
struct ScrollPaint {
    groups: Vec<ScrollGroup>,
    offsets: Vec<(usize, [f32; 2])>,
    signature: Option<ScrollPaintSignature>,
    unsupported: Option<ScrollPaintFallback>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ScrollPaintSignature {
    tree: TreeId,
    root: NodeId,
    surface: fret_render::UiSurface,
    mapping: Option<SurfaceMapping>,
    list: fret_render::DrawListCacheKey,
    order: u64,
    layout: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ScrollGroup {
    node: NodeId,
    anchor: [f32; 2],
    axes: [bool; 2],
}

impl ScrollPaint {
    fn update_offsets(&mut self, tree: &UiTree, scale: f32) -> bool {
        for (group, (_, translation)) in self.groups.iter().zip(&mut self.offsets) {
            let offset = tree.visual_scroll_offset(group.node);
            if (0..2).any(|axis| {
                let delta = (offset[axis] - group.anchor[axis]) * scale;
                !delta.is_finite()
                    || delta.abs() > SCROLL_OVERSCAN
                    || (!group.axes[axis] && offset[axis] != 0.0)
            }) {
                return false;
            }
            *translation = offset.map(|value| -value);
        }
        true
    }

    fn draw_list<'a>(&'a self, list: &'a DrawList) -> ScrollDrawList<'a> {
        ScrollDrawList::Scroll {
            list,
            offsets: &self.offsets,
        }
    }

    fn rebuild_reason(
        &self,
        update: ScrollPaintUpdate,
        signature: ScrollPaintSignature,
        fonts: fret_render::FontScope,
    ) -> Option<ScrollPaintFallback> {
        use ScrollPaintFallback as Reason;
        if update == ScrollPaintUpdate::Rebuild {
            return Some(Reason::RebuildRequested);
        }
        let Some(previous) = self.signature else {
            return Some(Reason::FirstExtraction);
        };
        if (
            previous.tree,
            previous.root,
            previous.surface,
            previous.mapping,
        ) != (
            signature.tree,
            signature.root,
            signature.surface,
            signature.mapping,
        ) {
            Some(Reason::ScaleOrSurfaceChanged)
        } else if previous.order != signature.order {
            Some(Reason::DirtyOrder)
        } else if previous.layout != signature.layout {
            Some(Reason::DirtyLayout)
        } else if signature.list.font_scope != fonts {
            Some(Reason::FontScopeChanged)
        } else if previous.list != signature.list {
            Some(Reason::DrawListChanged)
        } else {
            None
        }
    }
}

#[derive(Debug, Default)]
struct PaintOrder {
    revision: Option<u64>,
    nodes: Vec<PaintNode>,
    subtrees: SubtreeCache,
}

#[derive(Debug, Default)]
struct PreviewCache {
    orders: Vec<((TreeId, NodeId), PaintOrder)>,
    active: Vec<ActivePreview>,
}

#[derive(Debug)]
struct ActivePreview {
    order: usize,
    anchor: NodeId,
    space: ProjectionSpace,
    includes_root: bool,
}

impl PreviewCache {
    fn refresh(&mut self, tree: &UiTree, root: NodeId, stack: &mut Vec<Visit>) {
        self.active.clear();
        let mut used = 0;
        for (subtree, anchor, space, includes_root) in tree.drag_subtree_previews(root) {
            let key = (tree.id(), subtree);
            let index = self.orders[..used]
                .iter()
                .position(|(cached, _)| *cached == key)
                .unwrap_or_else(|| {
                    if let Some(offset) = self.orders[used..]
                        .iter()
                        .position(|(cached, _)| *cached == key)
                    {
                        self.orders.swap(used, used + offset);
                    } else if let Some((cached, order)) = self.orders.get_mut(used) {
                        *cached = key;
                        order.revision = None;
                    } else {
                        self.orders.push((key, PaintOrder::default()));
                    }
                    let index = used;
                    used += 1;
                    self.orders[index].1.refresh(tree, subtree, stack, false);
                    index
                });
            if !self.orders[index].1.nodes.is_empty() {
                self.active.push(ActivePreview {
                    order: index,
                    anchor,
                    space,
                    includes_root,
                });
            }
        }
    }
}

#[derive(Debug)]
struct PaintScope {
    end: usize,
    pops: [bool; 6],
    parent: PaintContext,
    overlay: Option<PaintOverlayContext>,
}

#[derive(Debug, Clone, Copy)]
struct PaintContext {
    opacity: f32,
    clip: Option<Rect>,
    focus_clip_count: usize,
    space: ProjectionSpace,
    subpixel: bool,
    layout_origin: Option<[f32; 2]>,
    scroll_group: bool,
}

#[derive(Debug, Clone, Copy)]
struct PaintNode {
    id: NodeId,
    end: usize,
    has_children: bool,
    cache_candidate: bool,
}

impl PaintNode {
    #[inline]
    fn rect(self, tree: &UiTree, layout_origin: Option<[f32; 2]>) -> Option<Rect> {
        match layout_origin {
            Some(origin) => tree
                .exit_snapshot_bounds(self.id)
                .or_else(|| Some(tree.local_bounds(self.id)?.translated(origin))),
            None => tree.bounds(self.id),
        }
    }
}

impl PaintOrder {
    fn refresh(&mut self, tree: &UiTree, root: NodeId, stack: &mut Vec<Visit>, layers: bool) {
        let revision = Some(tree.paint_order_revision());
        if self.revision == revision {
            return;
        }

        stack.clear();
        self.nodes.clear();
        self.revision = revision;
        if tree.has_presentation_flag(root, SemanticsFlags::HIDDEN) {
            return;
        }
        if layers {
            stack.extend(tree.surface_layers(root).rev().filter_map(|layer| {
                (layer.root != root).then_some(Visit::Node(layer.root, (0, 0)))
            }));
        }
        stack.push(Visit::Node(root, (0, 0)));
        while let Some(visit) = stack.pop() {
            let id = match visit {
                Visit::Node(id, _) => id,
                Visit::Exit(start) => {
                    self.nodes[start].end = self.nodes.len();
                    continue;
                }
            };
            if !tree.eligibility(id).is_painted() {
                continue;
            }
            let start = self.nodes.len();
            let has_children = !tree.children(id).is_empty();
            self.nodes.push(PaintNode {
                id,
                end: start + 1,
                has_children,
                cache_candidate: false,
            });
            if !has_children {
                continue;
            }
            stack.push(Visit::Exit(start));
            let start = stack.len();
            let mut previous_z = i32::MAX;
            let mut sorted = true;
            let children = tree.inline_children(id).rev().enumerate();
            stack.extend(children.map(|(sibling, child)| {
                let z = tree.styles.flags[child].z_index;
                sorted &= z <= std::mem::replace(&mut previous_z, z);
                Visit::Node(child, (z, sibling))
            }));
            if !sorted {
                stack[start..].sort_unstable_by_key(|visit| match *visit {
                    Visit::Node(_, (z, sibling)) => (Reverse(z), sibling),
                    Visit::Exit(_) => unreachable!("sorting only siblings"),
                });
            }
        }
        if layers {
            SubtreeCache::select(&mut self.nodes);
        }
    }
}

/// Per-extraction custom paint, called after the node's inline children and before its siblings.
/// The overlay inherits ancestor clips, the node transform and group compositing, but not the
/// node's child clip or scroll offset. It has no effect on layout, hit testing or semantics.
pub trait PaintOverlay {
    /// Returns a conservative footprint in the same draw-coordinate space as `bounds`, or `None`
    /// for nodes with no overlay. This query can be repeated and must stay consistent throughout
    /// extraction so group-opacity analysis uses the same geometry as the painter.
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect>;

    /// Appends commands within the declared footprint, with any clip/layer/transform pushes
    /// balanced before returning. Apply `context.opacity` to the appended content once.
    fn paint(&mut self, tree: &UiTree, context: PaintOverlayContext, out: &mut DrawList);
}

/// Paint state for one overlay in the existing surface draw stream.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct PaintOverlayContext {
    /// Node at whose overlay insertion point the callback runs.
    pub node: NodeId,
    /// Node rectangle before the transforms already on the command stack.
    pub bounds: Rect,
    /// Folded paint opacity; `1.0` inside an isolated layer which applies the fade.
    pub opacity: f32,
}

/// Rebuilds the visible command stream using the layout already computed for `root`.
/// Sibling subtrees paint in ascending `z_index`, with insertion order breaking ties.
/// Reuse `paint_cache` across frames. Paint order is cached, while bounds, colors, and
/// glyphs use the current node data and reuse draw-list capacity and cached glyph runs.
pub fn extract_draw_list(
    tree: &UiTree,
    root: NodeId,
    text_cache: &mut TextLayoutCache,
    paint_cache: &mut PaintCache,
    scale_factor: f32,
    out: &mut DrawList,
) {
    extract_draw_list_unobserved(tree, root, text_cache, paint_cache, scale_factor, out);
    tree.observe_frame(out);
}

/// Enables tracking, extracts and observes the frame, and returns its logical damage.
/// Reuse `paint_cache` with the target to compare subsequent frames.
pub fn extract_draw_list_with_damage(
    tree: &UiTree,
    root: NodeId,
    text_cache: &mut TextLayoutCache,
    paint_cache: &mut PaintCache,
    scale_factor: f32,
    out: &mut DrawList,
) -> DamageRegion {
    paint_cache.enable_damage_tracking();
    extract_draw_list(tree, root, text_cache, paint_cache, scale_factor, out);
    paint_cache.damage_region()
}

/// Extracts the same commands as [`extract_draw_list`] without observing the frame or
/// draining pending frame statistics.
pub fn extract_draw_list_unobserved(
    tree: &UiTree,
    root: NodeId,
    text_cache: &mut TextLayoutCache,
    paint_cache: &mut PaintCache,
    scale_factor: f32,
    out: &mut DrawList,
) {
    extract::<false>(
        tree,
        root,
        text_cache,
        paint_cache,
        scale_factor,
        out,
        ExtractionHooks::default(),
    );
}

/// Extracts a reusable overscanned stream for static, non-virtual 2D scroll views.
/// The caller owns invalidation and supplies `OffsetsOnly` after a scroll-only update.
/// Within 256 physical pixels of the quantized anchor, only group offsets are sampled.
/// The fast path supports translated boxes with fills, borders and rounded corners.
/// Streams with glyphs, textures, decorations, compositing or nontranslation
/// transforms use ordinary visible extraction.
/// Use ordinary extraction for host paint overlays or CPU presentation. A caller switching
/// from `Scroll` to the ordinary path must extract a fresh visible list before presenting.
pub fn extract_scroll_draw_list<'a>(
    tree: &UiTree,
    root: NodeId,
    text_cache: &mut TextLayoutCache,
    paint_cache: &'a mut PaintCache,
    surface: fret_render::UiSurface,
    out: &'a mut DrawList,
    update: ScrollPaintUpdate,
) -> ScrollDrawList<'a> {
    use ScrollPaintFallback as Reason;
    paint_cache.last_stats = PaintExtractionStats::default();
    let mut scroll = paint_cache.scroll.take().unwrap_or_default();
    let mapping = tree.surface_mapping(root);
    let scale = mapping.map_or(surface.scale_factor(), SurfaceMapping::scale);
    let signature = |list: &DrawList| ScrollPaintSignature {
        tree: tree.id(),
        root,
        surface,
        mapping,
        list: list.cache_key(),
        order: tree.paint_order_revision(),
        layout: tree.settled_layout_revision(),
    };
    let rebuild = scroll.rebuild_reason(update, signature(out), text_cache.font_scope());
    if rebuild.is_none() && paint_cache.damage.is_none() && scroll.update_offsets(tree, scale) {
        paint_cache.last_stats.scroll = ScrollPaintPath::Hit;
        paint_cache.verify_scroll(tree, root, text_cache, surface, out, &scroll);
        return paint_cache.scroll.insert(scroll).draw_list(out);
    }
    scroll.signature = None;
    scroll.groups.clear();
    scroll.offsets.clear();
    let (width, height) = surface.logical_size();
    scroll.unsupported = if paint_cache.damage.is_some() {
        Some(Reason::DamageTracking)
    } else if matches!(surface, fret_render::UiSurface::WorldSpace3D { .. })
        || scale != surface.scale_factor()
        || ![scale, width * scale, height * scale]
            .into_iter()
            .all(|value| value > 0.0 && value.is_finite())
    {
        Some(Reason::UnsupportedSurface)
    } else if tree.has_sticky_nodes() {
        Some(Reason::StickyNodes)
    } else if tree.surface_layers(root).any(|layer| layer.root != root) {
        Some(Reason::SurfaceLayers)
    } else {
        None
    };
    if scroll.unsupported.is_none() {
        // Discover support from the same traversal as paint extraction.
        extract_impl::<false>(
            tree,
            root,
            text_cache,
            paint_cache,
            scale,
            out,
            ExtractionHooks {
                scroll_paint: Some(&mut scroll),
                ..ExtractionHooks::default()
            },
        );
        if scroll.unsupported.is_none() && scroll.groups.is_empty() {
            if let Some(verify) = &mut paint_cache.verifier {
                verify.begin(tree, root, None, out);
                verify.check::<false>(tree, root, text_cache, scale, out, DamageRegion::FULL);
            }
            paint_cache.last_stats.scroll = ScrollPaintPath::Visible(Reason::NoScrollGroups);
            paint_cache.scroll = Some(scroll);
            return ScrollDrawList::Visible(out);
        }
        if scroll.unsupported.is_none() && scroll.update_offsets(tree, scale) {
            paint_cache.last_stats.scroll =
                ScrollPaintPath::Rebuilt(rebuild.unwrap_or(Reason::OffsetOutsideOverscan));
            paint_cache.verify_scroll(tree, root, text_cache, surface, out, &scroll);
            scroll.signature = Some(signature(out));
            return paint_cache.scroll.insert(scroll).draw_list(out);
        }
    }
    extract_draw_list_unobserved(tree, root, text_cache, paint_cache, scale, out);
    paint_cache.last_stats.scroll =
        ScrollPaintPath::Visible(scroll.unsupported.unwrap_or(Reason::OffsetOutsideOverscan));
    paint_cache.scroll = Some(scroll);
    ScrollDrawList::Visible(out)
}

/// Extracts a public capture of the laid-out surface. Omits secret text, including
/// masking glyphs, placeholders, selections, and carets, while retaining editor chrome.
/// Use a separate paint cache and draw list from the live surface.
pub fn extract_public_draw_list(
    tree: &UiTree,
    root: NodeId,
    text_cache: &mut TextLayoutCache,
    paint_cache: &mut PaintCache,
    scale_factor: f32,
    out: &mut DrawList,
) {
    extract::<true>(
        tree,
        root,
        text_cache,
        paint_cache,
        scale_factor,
        out,
        ExtractionHooks::default(),
    );
}

/// Extracts and observes one frame, borrowing a post-children overlay for this extraction only.
/// Invalidate paint when caller-owned overlay state changes and the draw list is reused.
pub fn extract_draw_list_with_overlay(
    tree: &UiTree,
    root: NodeId,
    text_cache: &mut TextLayoutCache,
    paint_cache: &mut PaintCache,
    scale_factor: f32,
    out: &mut DrawList,
    overlay: &mut dyn PaintOverlay,
) {
    extract::<false>(
        tree,
        root,
        text_cache,
        paint_cache,
        scale_factor,
        out,
        ExtractionHooks {
            overlay: Some(overlay),
            ..Default::default()
        },
    );
    tree.observe_frame(out);
}

fn extract<const PUBLIC: bool>(
    tree: &UiTree,
    root: NodeId,
    text_cache: &mut TextLayoutCache,
    paint_cache: &mut PaintCache,
    scale_factor: f32,
    out: &mut DrawList,
    hooks: ExtractionHooks<'_>,
) {
    if let Some(scroll) = &mut paint_cache.scroll {
        scroll.signature = None;
    }
    let mut verifier = hooks
        .overlay
        .is_none()
        .then(|| paint_cache.verifier.take())
        .flatten();
    if let Some(verify) = &mut verifier {
        verify.begin(tree, root, paint_cache.damage.as_deref(), out);
    }
    extract_impl::<PUBLIC>(
        tree,
        root,
        text_cache,
        paint_cache,
        scale_factor,
        out,
        hooks,
    );
    if let Some(mut verify) = verifier {
        verify.check::<PUBLIC>(
            tree,
            root,
            text_cache,
            scale_factor,
            out,
            paint_cache.damage_region(),
        );
        paint_cache.verifier = Some(verify);
    }
}

fn extract_impl<const PUBLIC: bool>(
    tree: &UiTree,
    root: NodeId,
    text_cache: &mut TextLayoutCache,
    paint_cache: &mut PaintCache,
    scale_factor: f32,
    out: &mut DrawList,
    mut hooks: ExtractionHooks<'_>,
) {
    paint_cache.last_stats = PaintExtractionStats::default();
    let mut scroll_paint = hooks.scroll_paint.take();
    out.recycle_frame();
    let mapping = tree.surface_mapping(root);
    let scale_factor = mapping.map_or(scale_factor, SurfaceMapping::scale);
    text_cache.bind_tree(tree, scale_factor);
    out.set_font_scope(text_cache.font_scope());
    paint_cache.prune_removed(tree, root);
    let PaintCache {
        orders,
        previews,
        stack,
        scopes,
        focus_clips,
        footprints,
        damage,
        last_stats,
        bypass_subtrees,
        ..
    } = paint_cache;
    let key = (tree.id(), root);
    if tree.kind(root).is_none() {
        orders.remove(&key);
        if let Some(damage) = damage.as_mut() {
            last_stats.damage = damage.remove_surface(key);
        }
        return;
    }
    let order = orders.entry(key).or_default();
    order.refresh(tree, root, stack, true);
    let (mut order, subtrees) = (order.nodes.as_slice(), &mut order.subtrees);
    previews.refresh(tree, root, stack);
    if let Some(scroll) = &mut scroll_paint
        && !previews.active.is_empty()
    {
        scroll.unsupported = Some(ScrollPaintFallback::OverlayOrPreviewActive);
        return;
    }
    let mut remaining_previews = previews.active.iter();
    scopes.clear();
    focus_clips.clear();
    footprints.clear();
    let root_font_size = tree.layout_font_size(root);
    let grid = tree.screen_snap(root);
    if mapping.is_none()
        && let Some((_, origin)) = grid
    {
        out.set_pixel_origin(origin);
    }
    let plain_snap = grid.and_then(|grid| snap_world(grid, Affine2d::IDENTITY));
    let styles = &tree.styles;
    let track_focus_clips = !styles.decorations.is_empty() && tree.focused_seats().next().is_some();
    let mapped_clip = mapping.and_then(|map| {
        let letterbox = map.letterbox_clip()?;
        let physical = map.physical_content_rect();
        out.push_transform(
            Affine2d::translation([physical.x / map.scale(), physical.y / map.scale()]).matrix(),
        );
        let shape = ClipBox::rect(letterbox);
        out.push(PushClip(ClipShape::Box(shape)));
        let contour = shape.resolve(plain_snap);
        if track_focus_clips {
            focus_clips.push(FocusClip {
                contour,
                inverse: Some(TransformSpace::IDENTITY.homography()),
            });
        }
        Some(contour.coarse_bounds(Affine2d::IDENTITY))
    });
    let has_transforms = tree.has_visual_transforms()
        || tree.has_paint_transforms()
        || tree.has_translation_motion();
    let plain_geometry = scroll_paint.is_none()
        && !has_transforms
        && hooks.overlay.is_none()
        && previews.active.is_empty();
    let has_clip_paths = !styles.clip_paths.is_empty();
    let has_color_matrices = !tree.color_matrices.is_empty();
    let has_quad_details = !(styles.border_widths.is_empty()
        && styles.border_inline_widths.is_empty()
        && styles.border_colors.is_empty()
        && styles.border_inline_colors.is_empty()
        && styles.logical_corners.is_empty()
        && styles.paint_borders.is_empty()
        && styles.decorations.is_empty()
        && styles.backdrop_blurs.is_empty());
    let scrims = modal_scrims(tree, root);
    let hooks_active =
        hooks.overlay.is_some() || hooks.text_spans.is_some() || !previews.active.is_empty();
    let subtree_block = if hooks_active {
        Some(SubtreeMissReason::OverlayOrPreviewActive)
    } else if PUBLIC
        || scroll_paint.is_some()
        || track_focus_clips
        || !scrims.is_empty()
        || tree.layers().len() != 0
        || tree.layers().contains(root)
        || tree.portal_host(root).is_some()
        || tree.exit_snapshot_portal_space(root).is_some()
    {
        Some(SubtreeMissReason::UnsupportedFeature)
    } else {
        None
    };
    if !*bypass_subtrees && subtree_block.is_none() {
        subtrees.begin(FrameInputs::new(
            tree,
            root,
            mapping,
            grid,
            scale_factor,
            out.font_scope(),
            [plain_geometry, has_quad_details],
        ));
    }
    let plain_subtrees =
        plain_geometry && !has_quad_details && !has_clip_paths && !has_color_matrices;
    let mut ctx = PaintContext {
        opacity: 1.0,
        clip: mapped_clip,
        focus_clip_count: focus_clips.len(),
        space: ProjectionSpace::new(TransformSpace::IDENTITY),
        subpixel: false,
        layout_origin: None,
        scroll_group: false,
    };
    let mut index = 0;
    let mut preview = None;
    let mut preview_includes_root = false;
    let mut capture: Option<Capture> = None;
    loop {
        loop {
            if let Some(capture) = capture
                .take_if(|capture| capture.end == index && capture.scope_depth == scopes.len())
            {
                last_stats.miss(subtrees.rich.finish(capture, out, damage.as_deref()));
            }
            let Some(scope) = scopes.pop_if(|scope| scope.end == index) else {
                break;
            };
            ctx = scope.parent;
            focus_clips.truncate(ctx.focus_clip_count);
            if scope.pops == [false; 6] && scope.overlay.is_none() {
                continue;
            }
            let mut pops = [
                PopTransform,
                PopClip,
                PopClip,
                PopLayer,
                PopClip,
                PopTransform,
            ]
            .into_iter()
            .zip(scope.pops);
            if let Some(context) = scope.overlay
                && let Some(overlay) = hooks.overlay.as_deref_mut()
            {
                out.extend_commands(
                    pops.by_ref()
                        .take(2)
                        .filter_map(|(cmd, pop)| pop.then_some(cmd)),
                );
                overlay.paint(tree, context, out);
                if let Some(damage) = damage.as_mut() {
                    damage.mark(PaintKey::Overlay(context.node), out);
                }
            }
            out.extend_commands(pops.filter_map(|(cmd, pop)| pop.then_some(cmd)));
        }
        let Some(&node) = order.get(index) else {
            if let Some(next) = remaining_previews.next() {
                let nodes = previews.orders[next.order].1.nodes.as_slice();
                out.push_transform(next.space.world.matrix());
                scopes.push(PaintScope {
                    end: nodes.len(),
                    pops: [true, false, false, false, false, false],
                    parent: ctx,
                    overlay: None,
                });
                ctx.space = next.space;
                order = nodes;
                index = 0;
                preview = nodes.first().map(|node| (node.id, next.anchor));
                preview_includes_root = next.includes_root;
                footprints.clear();
                hooks = ExtractionHooks::default();
                continue;
            }
            break;
        };
        let PaintNode { id, end, .. } = node;
        if node.cache_candidate && !*bypass_subtrees && preview.is_none() && capture.is_none() {
            if let Some(reason) = subtree_block {
                last_stats.miss(reason);
            } else {
                let initial = subtrees.initial_reason();
                let reason = match subtrees.rich.try_replay(
                    tree,
                    node,
                    ctx,
                    initial,
                    out,
                    damage.as_deref_mut(),
                ) {
                    Ok(()) => {
                        last_stats.subtree_hits += 1;
                        index = end;
                        continue;
                    }
                    Err(reason) => reason,
                };
                if plain_subtrees
                    && !ctx.subpixel
                    && ctx.clip.is_none()
                    && ctx.opacity == 1.0
                    && ctx.space.world == TransformSpace::IDENTITY
                {
                    match subtrees.emit(
                        tree,
                        &order[index..end],
                        ctx.layout_origin,
                        out,
                        damage.as_deref_mut(),
                        last_stats,
                    ) {
                        Outcome::Hit => {
                            last_stats.subtree_hits += 1;
                            index = end;
                            continue;
                        }
                        Outcome::Rebuilt(reason) => {
                            last_stats.miss(reason);
                            index = end;
                            continue;
                        }
                        Outcome::Unsupported => {}
                    }
                }
                let context = ProbeContext {
                    parent_origin: ctx.layout_origin,
                    transforms: has_transforms,
                    root_font_size,
                };
                if let Some(inherited) = InheritedPaint::new(tree, node, ctx)
                    && supports_rich(tree, &order[index..end], context, last_stats).is_some()
                {
                    capture = Some(subtrees.rich.capture(
                        node,
                        scopes.len(),
                        out,
                        damage.as_deref(),
                        reason,
                        Stamp {
                            revision: tree.subtree_paint_revision(id),
                            inherited,
                        },
                    ));
                } else {
                    subtrees.rich.discard(id);
                    last_stats.miss(SubtreeMissReason::UnsupportedFeature);
                }
            }
        }
        index += 1;
        if preview.is_none()
            && ctx.layout_origin.is_none()
            && previews.active.iter().any(|preview| preview.anchor == id)
        {
            index = end;
            continue;
        }
        if PUBLIC
            && tree.has_presentation_flag(
                id,
                SemanticsFlags::DEBUG_OVERLAY | SemanticsFlags::AGENT_HIDDEN,
            )
        {
            index = end;
            continue;
        }
        if preview.is_none()
            && tree.layers().contains(id)
            && tree.layers().is_placement_hidden(id)
            && !tree.is_exiting_snapshot(id)
        {
            index = end;
            continue;
        }
        if preview.is_none()
            && let Some(index) = scrims.iter().position(|scrim| scrim.layer.root == id)
            && paint_modal_scrim(tree, &scrims[index..], out)
            && let Some(damage) = damage.as_mut()
        {
            damage.mark(PaintKey::Scrim(id), out);
        }
        let frozen_portal = tree.exit_snapshot_portal_space(id);
        if preview.is_none() && (frozen_portal.is_some() || tree.portal_host(id).is_some()) {
            if let Some(scroll) = &mut scroll_paint {
                scroll.unsupported = Some(ScrollPaintFallback::SurfaceLayers);
                return;
            }
            let Some(((world, panel_clip), viewport)) = frozen_portal.or_else(|| {
                tree.portal_space(id)
                    .filter(|_| tree.portal_is_live(id))
                    .zip(tree.placement_viewport(root))
            }) else {
                index = end;
                continue;
            };
            let viewport_clip = ClipBox::rect(viewport);
            out.push(PushClip(ClipShape::Box(viewport_clip)));
            out.push_transform(world.matrix());
            if let Some(clip) = panel_clip {
                out.push(PushClip(ClipShape::Box(clip)));
            }
            scopes.push(PaintScope {
                end,
                pops: [false, true, false, false, false, false],
                parent: ctx,
                overlay: None,
            });
            if track_focus_clips {
                focus_clips.push(FocusClip {
                    contour: viewport_clip.resolve(plain_snap),
                    inverse: Some(TransformSpace::IDENTITY.homography()),
                });
                ctx.focus_clip_count = focus_clips.len();
            }
            scopes.push(PaintScope {
                end,
                pops: [false, panel_clip.is_some(), false, false, false, true],
                parent: ctx,
                overlay: None,
            });
            if track_focus_clips && let Some(clip) = panel_clip {
                focus_clips.push(FocusClip {
                    contour: clip.resolve(tree.space_snap(root, world)),
                    inverse: world.homography().inverse(),
                });
                ctx.focus_clip_count = focus_clips.len();
            }
            ctx.space = ProjectionSpace::new(world);
            ctx.subpixel = false;
            ctx.clip = Some(ctx.clip.map_or(viewport, |clip| {
                clip.intersection(viewport).unwrap_or_default()
            }));
        }
        let flags = styles.flags[id];
        let opacity = ctx.opacity * paint_opacity(flags.opacity);
        let Some(bounds) = (opacity > 0.0 || flags.blend_mode == BlendMode::DstIn)
            .then(|| node.rect(tree, ctx.layout_origin))
            .flatten()
        else {
            index = end;
            continue;
        };
        let clip_axes = if node.has_children {
            styles.clip_axes(id)
        } else {
            [false; 2]
        };
        let clips = clip_axes != [false; 2];
        let path = has_clip_paths.then(|| styles.box_clip_path(id)).flatten();
        let layout_origin = Some([bounds.x, bounds.y]);
        let color_matrix = has_color_matrices.then(|| tree.color_matrix(id)).flatten();
        let text_allowed = !PUBLIC || !tree.text_presentation(id).is_masked();
        let text_start = hooks.text_start(out);
        let scroll_axes = if scroll_paint.is_some() {
            flags.scroll_axes()
        } else {
            [false; 2]
        };
        if plain_geometry
            && !ctx.subpixel
            && !styles.preserves_pixel_edges(id)
            && ctx.space.world == TransformSpace::IDENTITY
            && !clips
            && path.is_none()
            && ctx.clip.is_none()
            && opacity == 1.0
            && flags.isolation == Isolation::Auto
            && flags.blend_mode == BlendMode::SrcOver
            && color_matrix.is_none()
        {
            if index < end && layout_origin != ctx.layout_origin {
                scopes.push(PaintScope {
                    end,
                    pops: [false; 6],
                    parent: ctx,
                    overlay: None,
                });
                ctx.layout_origin = layout_origin;
            }
            if bounds.width > 0.0 && bounds.height > 0.0 {
                let visual = &styles.visual[id];
                let kind = &tree.kinds[id];
                if matches!(kind, NodeKind::Box | NodeKind::Text(_))
                    && tree.themed_background(id) == Default::default()
                    && visual.border_color.a == 0.0
                    && visual.border_width == 0.0
                    && visual.corners == Default::default()
                    && (!has_quad_details
                        || !(styles.border_width_overrides(id).is_some()
                            || styles.border_inline_widths(id).is_some()
                            || styles.has_border_color_overrides(id)
                            || styles.logical_corners(id).is_some()
                            || styles.paint_border(id).is_some()
                            || styles.decoration(id).is_some()
                            || styles.backdrop_blur(id).is_some()))
                {
                    if visual.background.a > 0.0 {
                        out.push(DrawCmd::SdfQuad {
                            bounds,
                            fill: visual.background,
                            border_width: BorderWidths::default(),
                            paint: None,
                            opacity,
                        });
                    }
                    if text_allowed && let Some(content) = tree.text_content(id) {
                        text_cache.paint(
                            tree,
                            root,
                            (id, bounds, None),
                            (content, scale_factor, root_font_size, plain_snap),
                            opacity,
                            out,
                        );
                    }
                } else {
                    let style = PaintStyle::new(tree, id);
                    paint_node(
                        tree,
                        root,
                        id,
                        (&style, bounds, bounds, opacity, true, text_allowed),
                        (&mut *text_cache, scale_factor, root_font_size),
                        None,
                        (out, capture.as_ref().map(|_| &mut subtrees.rich)),
                    );
                }
            }
            hooks.record_text(id, text_start, out);
            if let Some(damage) = damage.as_mut() {
                damage.mark(PaintKey::node(id, preview.map(|(_, anchor)| anchor)), out);
            }
            continue;
        }
        let transforms = has_transforms
            && !(preview_includes_root && preview.is_some_and(|(root, _)| root == id));
        let mut sample = project_paint_box(tree, id, bounds, ctx.space, grid, transforms);
        let local = sample.local;
        let world = sample.space.world;
        let draw_bounds = sample.draw_bounds();
        let enters_subpixel =
            (sample.glide.is_some() || sample.space.preserve_pixel_edges) && !ctx.subpixel;
        let subpixel = ctx.subpixel || enters_subpixel;
        if subpixel {
            sample.snap = None;
        }
        let mut polygon = path.and_then(|path| path.resolve(draw_bounds));
        let invalid_path = path.is_some() && polygon.is_none();
        if invalid_path && flags.blend_mode != BlendMode::DstIn {
            index = end;
            continue;
        }
        let mut style = PaintStyle::new(tree, id);
        let mut child_clip =
            clips.then(|| sample.clip(tree.padding_clip(id, sample.outer, clip_axes)));
        if let Some(glide) = sample.glide {
            style.border = glide.current.border(style.border);
        }
        if !focus_clips.is_empty()
            && let Some(decoration) = style.decoration
            && tree
                .pseudo_state(id)
                .intersects(PseudoState::FOCUSED | PseudoState::FOCUS_VISIBLE_WITHIN)
        {
            style.ring_offset =
                focus_ring::inset_offset(decoration, draw_bounds, world, sample.snap, focus_clips);
        }
        let translation = match world.affine().map(Affine2d::to_cols_array) {
            Some([1.0, 0.0, 0.0, 1.0, x, y]) => Some([x, y]),
            _ => None,
        };
        let active_clip = translation.and(ctx.clip);
        let mut descendant_clip = active_clip;
        let child_contour = child_clip
            .filter(|_| translation.is_some() || track_focus_clips)
            .map(|shape| shape.resolve(sample.snap));
        if let Some(contour) = child_contour.filter(|_| translation.is_some()) {
            descendant_clip = world.contour_bounds(contour).and_then(|scissor| {
                active_clip.map_or(Some(scissor), |clip| clip.intersection(scissor))
            });
            if descendant_clip.is_none() {
                child_clip = None;
                index = end;
            }
        }
        let branch = index < end;
        let mut scroll = (has_transforms && branch)
            .then(|| tree.visual_scroll_offset(id))
            .filter(|v| *v != [0.0; 2])
            .map(|v| TransformSpace::Affine(Affine2d::translation(v.map(|v| -v))));
        let offset = translation.unwrap_or_default();
        let mut child_space = scroll.map_or(sample.space, |scroll| sample.space.compose(scroll));
        let paints_overlay =
            overlay_bounds(hooks.overlay.as_deref(), id, draw_bounds).is_some_and(|rect| {
                active_clip.is_none_or(|clip| clip.intersection(rect.translated(offset)).is_some())
            });
        if let Some(state) = scroll_paint.as_deref_mut()
            && branch
            && opacity < 1.0
        {
            // As new descendants enter the clip, overlap can create an isolation layer.
            state.unsupported = Some(ScrollPaintFallback::UnsupportedFeature);
            return;
        }
        let isolated = flags.isolation == Isolation::Isolate
            || flags.blend_mode != BlendMode::SrcOver
            || color_matrix.is_some()
            || opacity < 1.0
                && (paints_overlay
                    || footprints.overlap(
                        tree,
                        order,
                        (id, bounds, sample),
                        index..end,
                        (has_transforms, grid, hooks.overlay.as_deref()),
                        (active_clip, descendant_clip, child_space),
                    ));

        if let Some(state) = scroll_paint.as_deref_mut()
            && (isolated
                || paints_backdrop(tree, id, style.backdrop_blur)
                || tree.themed_background(id) != Default::default()
                || style.decoration.is_some()
                || style.border_colors.is_some()
                || path.is_some()
                || subpixel
                || translation.is_none()
                || !matches!(tree.kinds[id], NodeKind::Box)
                || (ctx.scroll_group && (local.is_some() || clips || scroll.is_some())))
        {
            state.unsupported = Some(ScrollPaintFallback::UnsupportedFeature);
            return;
        }
        let mut group = None;
        if let Some(state) = scroll_paint.as_deref_mut()
            && branch
            && scroll_axes != [false; 2]
        {
            let (Some(shift), Some(real_clip)) = (translation, descendant_clip) else {
                state.unsupported = Some(ScrollPaintFallback::UnsupportedFeature);
                return;
            };
            if ctx.scroll_group || child_clip.is_none() {
                state.unsupported = Some(ScrollPaintFallback::UnsupportedFeature);
                return;
            }
            let visual = tree.visual_scroll_offset(id);
            let quantized = || {
                std::array::from_fn(|axis| {
                    if scroll_axes[axis] {
                        (visual[axis] * scale_factor / SCROLL_OVERSCAN).round() * SCROLL_OVERSCAN
                            / scale_factor
                    } else {
                        0.0
                    }
                })
            };
            let anchor = hooks
                .scroll_anchors
                .get(state.groups.len())
                .filter(|group| group.node == id)
                .map_or_else(quantized, |group| group.anchor);
            let pad = (SCROLL_OVERSCAN + 2.0) / scale_factor;
            let insets = BorderWidths([
                if scroll_axes[0] { pad } else { 0.0 },
                if scroll_axes[0] { pad } else { 0.0 },
                if scroll_axes[1] { pad } else { 0.0 },
                if scroll_axes[1] { pad } else { 0.0 },
            ]);
            let anchor_transform = Affine2d::translation(anchor.map(|value| -value));
            scroll = Some(TransformSpace::Affine(anchor_transform));
            child_space = sample
                .space
                .compose(TransformSpace::Affine(anchor_transform));
            descendant_clip = Some(real_clip.outset(insets, 0.0));
            if !shift.into_iter().chain(anchor).all(f32::is_finite) || !pad.is_finite() {
                state.unsupported = Some(ScrollPaintFallback::UnsupportedFeature);
                return;
            }
            group = Some(ScrollGroup {
                node: id,
                anchor,
                axes: scroll_axes,
            });
        }

        let draw_space = local.or_else(|| enters_subpixel.then_some(TransformSpace::IDENTITY));
        if let Some(local) = draw_space {
            let snap = if enters_subpixel {
                SnapMode::Preserve
            } else {
                SnapMode::Pixel
            };
            out.push_transform_with_snap(local.matrix(), snap);
        }
        let outer_path = polygon.is_some() && flags.blend_mode != BlendMode::DstIn;
        let inner_path = polygon.is_some() && flags.blend_mode == BlendMode::DstIn;
        if outer_path && let Some(polygon) = polygon.take() {
            out.push_clip_polygon(polygon);
        }
        let opacity = if isolated {
            let color_matrix = color_matrix.map(|matrix| out.push_color_matrix(*matrix));
            out.push(PushLayer {
                opacity,
                blend_mode: flags.blend_mode,
                bounds: draw_bounds,
                color_matrix,
            });
            if opacity == 0.0 || invalid_path {
                out.push(PopLayer);
                if outer_path {
                    out.push(PopClip);
                }
                if draw_space.is_some() {
                    out.push(PopTransform);
                }
                if let Some(damage) = damage.as_mut() {
                    damage.mark(PaintKey::node(id, preview.map(|(_, anchor)| anchor)), out);
                }
                index = end;
                continue;
            }
            1.0
        } else {
            opacity
        };
        if inner_path && let Some(polygon) = polygon {
            out.push_clip_polygon(polygon);
        }
        let drawable = draw_bounds.width > 0.0 && draw_bounds.height > 0.0;
        let visible = drawable
            && active_clip.is_none_or(|clip| {
                let visible = |rect: Rect| {
                    let surface = rect.translated(offset);
                    clip.intersection(surface).is_some()
                        || clip
                            .intersection(
                                surface.outset(style.border.sanitized(), quad_outset(&style)),
                            )
                            .is_some()
                };
                visible(draw_bounds)
                    || !subpixel
                        && sample
                            .snap
                            .is_some_and(|snap| visible(snap.rect(draw_bounds)))
            });
        let hidden_text = text_allowed && !visible && drawable && tree.text_content(id).is_some();
        if hidden_text && let Some(capture) = &mut capture {
            capture.disable();
        }
        let visible_stroke = if !visible
            && drawable
            && let NodeKind::Icon(icon) = &tree.kinds[id]
            && icon.stroke_outset() > 0.0
        {
            icon_paint_bounds(tree, id, icon, sample.space).is_some_and(|paint| {
                active_clip.is_none_or(|clip| {
                    let fringe = 1.5 / scale_factor.max(f32::MIN_POSITIVE);
                    clip.intersection(paint.outset(BorderWidths::default(), fringe))
                        .is_some()
                })
            })
        } else {
            false
        };
        if visible
            || visible_stroke
            || hidden_text
                && active_clip.is_none_or(|clip| {
                    text_cache.may_paint(
                        tree,
                        (id, bounds),
                        offset,
                        clip,
                        (scale_factor, root_font_size, sample.snap),
                    )
                })
        {
            let text = (&mut *text_cache, scale_factor, root_font_size);
            paint_node(
                tree,
                root,
                id,
                (&style, draw_bounds, bounds, opacity, visible, text_allowed),
                text,
                Some(sample),
                (out, capture.as_ref().map(|_| &mut subtrees.rich)),
            );
        }
        hooks.record_text(id, text_start, out);
        if let Some(damage) = damage.as_mut() {
            damage.mark(PaintKey::node(id, preview.map(|(_, anchor)| anchor)), out);
        }
        if let Some(child_clip) = child_clip {
            out.push(PushClip(ClipShape::Box(child_clip)));
            if track_focus_clips && let Some(contour) = child_contour {
                // Keep the clip in its pre-scroll space so a descendant's world transform
                // maps scroll content coordinates into this contour's coordinates.
                focus_clips.push(FocusClip {
                    contour,
                    inverse: world.homography().inverse(),
                });
            }
        }
        if let Some(scroll) = scroll {
            if let Some((state, group)) = scroll_paint.as_deref_mut().zip(group) {
                state.groups.push(group);
                state
                    .offsets
                    .push((out.commands().len(), group.anchor.map(|value| -value)));
            }
            out.push_transform(scroll.matrix());
        }
        let pops = [
            scroll.is_some(),
            child_clip.is_some(),
            inner_path,
            isolated,
            outer_path,
            draw_space.is_some(),
        ];
        if paints_overlay
            || pops != [false; 6]
            || (branch && (layout_origin != ctx.layout_origin || opacity != ctx.opacity))
        {
            scopes.push(PaintScope {
                end,
                pops,
                parent: ctx,
                overlay: paints_overlay.then_some(PaintOverlayContext {
                    node: id,
                    bounds: draw_bounds,
                    opacity,
                }),
            });
            ctx = PaintContext {
                opacity,
                clip: descendant_clip,
                focus_clip_count: focus_clips.len(),
                space: child_space,
                subpixel,
                layout_origin,
                scroll_group: ctx.scroll_group || group.is_some(),
            };
        }
    }
    if mapped_clip.is_some() {
        out.extend_commands([PopClip, PopTransform]);
    }
    if !*bypass_subtrees && subtree_block.is_none() {
        subtrees.end_frame();
    }
    if let Some(damage) = damage {
        last_stats.damage = damage.finish(key, out, text_cache, scale_factor);
    }
}

fn overlay_bounds(overlay: Option<&dyn PaintOverlay>, node: NodeId, bounds: Rect) -> Option<Rect> {
    overlay?
        .bounds(node, bounds)
        .filter(|&rect| isolation::has_area(rect))
}

#[derive(Clone, Copy)]
struct ModalScrim {
    layer: Layer,
    extent: Option<NodeId>,
    bounds: Rect,
    panel_clip: Option<(TransformSpace, ClipBox)>,
    presence: f32,
}

fn modal_scrims(tree: &UiTree, surface: NodeId) -> SmallVec<[ModalScrim; 4]> {
    let mut scrims = SmallVec::new();
    if !tree.is_available(surface) {
        return scrims;
    }
    let Some(viewport) = tree.placement_viewport(surface) else {
        return scrims;
    };
    for layer in tree
        .surface_layers(surface)
        .filter(|layer| layer.kind == LayerKind::Modal)
    {
        let eligibility = tree.eligibility(layer.root);
        let exiting = tree.pseudo_state(layer.root).contains(PseudoState::EXITING);
        if !(eligibility.is_interaction_branch()
            && tree.interaction_mount_live(layer.root)
            && tree.portal_is_live(layer.root)
            || exiting && eligibility.is_painted())
        {
            continue;
        }
        let extent = tree.layer_local_extent(layer.root);
        let (bounds, panel_clip) = if extent.is_none() {
            (viewport, None)
        } else if tree.portal_modal_panel(layer.root).is_some() {
            let Some((bounds, world, clip)) = tree.portal_modal_area(layer.root) else {
                continue;
            };
            let contour = clip.resolve(tree.space_snap(layer.root, world));
            let rectangular = contour.axes == [true; 2]
                && contour.radii == [0.0; 4]
                && world.affine().is_some_and(|affine| {
                    let [_, b, c, _, _, _] = affine.to_cols_array();
                    b == 0.0 && c == 0.0
                });
            if rectangular {
                let Some(bounds) = world
                    .contour_bounds(contour)
                    .and_then(|rect| rect.intersection(bounds))
                else {
                    continue;
                };
                (bounds, None)
            } else {
                (bounds, Some((world, clip)))
            }
        } else {
            let Some(bounds) = extent
                .and_then(|node| tree.mount_interaction_bounds(node))
                .and_then(|bounds| bounds.intersection(viewport))
            else {
                continue;
            };
            (bounds, None)
        };
        let mut presence = paint_opacity(tree.styles.flags[layer.root].opacity)
            * paint_opacity(layer.scrim_opacity);
        if panel_clip.is_some() {
            presence *= scrims
                .iter()
                .filter(|scrim: &&ModalScrim| {
                    scrim.extent.is_none()
                        && (scrim.layer.scrim_color.a > 0.0 || scrim.layer.backdrop_blur > 0.0)
                })
                .map(|scrim| 1.0 - scrim.presence)
                .product::<f32>();
        }
        if presence > 0.0 {
            scrims.push(ModalScrim {
                layer,
                extent,
                bounds,
                panel_clip,
                presence,
            });
        }
    }
    scrims
}

#[derive(Clone, Copy)]
struct ScrimRegion {
    bounds: Rect,
    remaining: f32,
    upper_alpha: f32,
}

impl ScrimRegion {
    fn cover(&mut self, upper: ModalScrim) {
        let weight = self.remaining * upper.presence;
        self.upper_alpha += weight * paint_opacity(upper.layer.scrim_color.a);
        self.remaining -= weight;
    }

    fn outside(self, inside: Rect) -> impl Iterator<Item = Self> {
        let [x, y] = [self.bounds.x, self.bounds.y];
        let right = x + self.bounds.width;
        let bottom = y + self.bounds.height;
        let inside_right = inside.x + inside.width;
        let inside_bottom = inside.y + inside.height;
        [
            Rect::new(x, y, self.bounds.width, inside.y - y),
            Rect::new(x, inside_bottom, self.bounds.width, bottom - inside_bottom),
            Rect::new(x, inside.y, inside.x - x, inside.height),
            Rect::new(inside_right, inside.y, right - inside_right, inside.height),
        ]
        .into_iter()
        .filter(|&bounds| isolation::has_area(bounds))
        .map(move |bounds| Self { bounds, ..self })
    }
}

// Keep each contribution at its own z position. Normalize the lower alpha for
// source-over compositing so the backdrop gets one crossfade in each region.
fn paint_modal_scrim(tree: &UiTree, stack: &[ModalScrim], out: &mut DrawList) -> bool {
    let [scrim, upper @ ..] = stack else {
        return false;
    };
    let mut regions: SmallVec<[_; 4]> = smallvec![ScrimRegion {
        bounds: scrim.bounds,
        remaining: 1.0,
        upper_alpha: 0.0,
    }];
    for &upper in upper.iter().rev() {
        if upper.extent.is_none() || upper.extent == scrim.extent {
            for region in &mut regions {
                region.cover(upper);
            }
        } else if upper.panel_clip.is_none() {
            for index in 0..regions.len() {
                let region = regions[index];
                if region.remaining > 0.0
                    && let Some(overlap) = region.bounds.intersection(upper.bounds)
                {
                    regions.extend(region.outside(overlap));
                    regions[index].bounds = overlap;
                    regions[index].cover(upper);
                }
            }
        }
    }
    let mut painted = false;
    for region in regions {
        let weight = scrim.presence * region.remaining;
        let fill = Color {
            a: if region.upper_alpha < 1.0 {
                paint_opacity(scrim.layer.scrim_color.a * weight / (1.0 - region.upper_alpha))
            } else {
                0.0
            },
            ..scrim.layer.scrim_color
        };
        let radius = scrim.layer.backdrop_blur * weight;
        let blur = radius.is_finite() && radius > 0.0;
        if fill.a == 0.0 && !blur {
            continue;
        }
        if let Some((world, clip)) = scrim.panel_clip {
            out.push_transform(world.matrix());
            out.push(PushClip(ClipShape::Box(clip)));
            out.push(PopTransform);
        }
        if blur {
            out.push(DrawCmd::BackdropBlur {
                bounds: region.bounds,
                corners: Default::default(),
                radius,
                opacity: 1.0,
                saturation: 1.0 + (tree.backdrop_saturation(scrim.layer.root) - 1.0) * weight,
            });
        }
        if fill.a > 0.0 {
            out.push(DrawCmd::SdfQuad {
                bounds: region.bounds,
                fill,
                border_width: BorderWidths::default(),
                paint: None,
                opacity: 1.0,
            });
        }
        if scrim.panel_clip.is_some() {
            out.push(PopClip);
        }
        painted = true;
    }
    painted
}

fn paint_opacity(opacity: f32) -> f32 {
    0.0_f32.max(opacity).min(1.0)
}

fn project_paint_box(
    tree: &UiTree,
    id: NodeId,
    bounds: Rect,
    mut parent: ProjectionSpace,
    grid: Option<PixelGrid>,
    transforms: bool,
) -> ProjectedBox {
    parent.preserve_pixel_edges |= tree.styles.preserves_pixel_edges(id);
    // A disabled grid also bypasses the snapped endpoints of an animated box.
    let grid = grid.filter(|_| !parent.preserve_pixel_edges);
    tree.project_box(
        id,
        bounds,
        parent,
        grid,
        transforms.then_some(ProjectionDomain::Paint),
    )
}

struct PaintStyle<'a> {
    visual: &'a VisualStyle,
    corners: Corners,
    border: BorderWidths,
    border_colors: Option<BorderColors>,
    decoration: Option<&'a QuadDecoration>,
    ring_offset: Option<f32>,
    backdrop_blur: f32,
}

impl<'a> PaintStyle<'a> {
    fn new(tree: &'a UiTree, id: NodeId) -> Self {
        let styles = &tree.styles;
        let direction = tree.layout.direction(id);
        Self {
            visual: &styles.visual[id],
            corners: styles.resolved_corners(id, direction),
            border: styles.painted_border(id, direction),
            border_colors: styles.resolved_border_colors(id, direction),
            decoration: styles.decoration(id),
            ring_offset: None,
            backdrop_blur: styles.backdrop_blur(id).copied().unwrap_or_default(),
        }
    }

    fn decoration_view(&self) -> Option<QuadDecorationView<'a>> {
        if self.decoration.is_none() && self.border_colors.is_none() {
            return None;
        }
        let mut view = self
            .decoration
            .map_or_else(QuadDecorationView::default, QuadDecoration::as_view);
        view.border_colors = self.border_colors;
        if let Some(offset) = self.ring_offset {
            view.ring_offset = offset;
        }
        Some(view)
    }

    fn paints_border(&self) -> bool {
        self.border_colors
            .map_or(self.visual.border_color.a > 0.0, BorderColors::any_visible)
    }

    fn quad_outsets(&self) -> (f32, Option<f32>) {
        self.decoration.map_or((0.0, None), |decoration| {
            quad_outsets(
                [
                    decoration.ring_width,
                    self.ring_offset.unwrap_or(decoration.ring_offset),
                ],
                decoration.ring_color.a,
                &decoration.shadows,
            )
        })
    }
}

fn paints_quad(style: &PaintStyle<'_>) -> bool {
    style.visual.background.a > 0.0
        || style.paints_border()
        || style
            .decoration
            .is_some_and(|decoration| *decoration != Default::default())
}

fn paints_backdrop(tree: &UiTree, id: NodeId, radius: f32) -> bool {
    radius.is_finite()
        && radius > 0.0
        && tree
            .layers()
            .layer(id)
            .is_none_or(|layer| layer.backdrop_blur <= 0.0)
}

fn quad_outset(style: &PaintStyle<'_>) -> f32 {
    let (shadow, ring) = style.quad_outsets();
    shadow.max(ring.unwrap_or(0.0))
}

fn quad_outsets(ring: [f32; 2], ring_alpha: f32, shadows: &[BoxShadow]) -> (f32, Option<f32>) {
    let finite = |value: f32| {
        if (12.0 * value).is_finite() {
            value
        } else {
            0.0
        }
    };
    let [width, offset] = ring.map(finite);
    let ring = (ring_alpha > 0.0 && width > 0.0).then_some((offset + width).max(0.0));
    let shadow = shadows
        .iter()
        .take(fret_render::MAX_BOX_SHADOWS)
        .fold(0.0_f32, |outset, shadow| outset.max(shadow.outer_outset()));
    (shadow, ring)
}

#[inline]
pub(crate) fn mirror_rtl(tree: &UiTree, id: NodeId) -> bool {
    tree.styles.rtl_mirrors.contains_key(id) && tree.layout.direction(id).is_rtl()
}

fn icon_reflection(tree: &UiTree, id: NodeId, content: Rect) -> Option<Affine2d> {
    mirror_rtl(tree, id).then(|| {
        Affine2d::from_cols(
            [-1.0, 0.0],
            [0.0, 1.0],
            [2.0 * content.x + content.width, 0.0],
        )
    })
}

fn icon_paint_bounds(
    tree: &UiTree,
    id: NodeId,
    icon: &Icon,
    space: ProjectionSpace,
) -> Option<Rect> {
    let content = tree
        .content_bounds(id)
        .filter(|&rect| isolation::has_area(rect))?;
    let world = icon_reflection(tree, id, content).map_or(space.world, |mirror| {
        space.world.compose(TransformSpace::Affine(mirror))
    });
    let snap = (!space.preserve_pixel_edges)
        .then(|| tree.space_snap(id, world))
        .flatten();
    world.bounds(icon.paint_bounds(content, snap))
}

fn paint_node_background(
    tree: &UiTree,
    id: NodeId,
    style: &PaintStyle<'_>,
    bounds: Rect,
    opacity: f32,
    out: &mut DrawList,
    cache: Option<&mut RichCache>,
) {
    let background = tree.themed_background(id);
    let (gradient, image) = if background == Default::default() {
        (None, None)
    } else {
        let slots = tree.resolve_themed_background(id, background, out);
        if let Some(cache) = cache {
            cache.bind_theme(id, out.commands().len(), slots);
        }
        slots
    };
    let view = style.decoration_view().map(|mut view| {
        if gradient.is_some() {
            view.gradient = None;
        }
        view
    });
    let border = style.border.sanitized();
    let fill = style.visual.background;
    let corners = style.corners;
    let push_fill = |out: &mut DrawList, paint| {
        if let Some(gradient) = gradient {
            out.push_gradient_quad(bounds, gradient, border, opacity, paint);
        } else {
            out.push_quad(bounds, fill, border, opacity, paint);
        }
    };
    let Some(image) = image else {
        if gradient.is_some() || paints_quad(style) {
            let decoration = view.map(|view| out.push_decoration_view(view));
            push_fill(
                out,
                QuadPaint {
                    border_color: style.visual.border_color,
                    corners,
                    decoration,
                },
            );
        }
        return;
    };

    let mut outer = SmallVec::<[BoxShadow; fret_render::MAX_BOX_SHADOWS]>::new();
    let mut inset = SmallVec::<[BoxShadow; fret_render::MAX_BOX_SHADOWS]>::new();
    if let Some(view) = view {
        for &shadow in view.shadows.iter().take(fret_render::MAX_BOX_SHADOWS) {
            if shadow.inset {
                inset.push(shadow);
            } else {
                outer.push(shadow);
            }
        }
    }
    if fill.a > 0.0
        || gradient.is_some()
        || !outer.is_empty()
        || view.is_some_and(|view| view.gradient.is_some())
    {
        let decoration = view.map(|view| {
            out.push_decoration_view(fret_render::QuadDecorationView {
                ring_width: 0.0,
                shadows: &outer,
                border_colors: None,
                ..view
            })
        });
        push_fill(
            out,
            QuadPaint {
                corners,
                decoration,
                ..Default::default()
            },
        );
    }
    out.push_bg_image(
        bounds,
        image,
        corners,
        opacity,
        tree.layout.direction(id).is_rtl(),
    );
    if style.paints_border()
        || !inset.is_empty()
        || view.is_some_and(|view| view.ring_width > 0.0 && view.ring_color.a > 0.0)
    {
        let decoration = view.map(|view| {
            out.push_decoration_view(fret_render::QuadDecorationView {
                gradient: None,
                shadows: &inset,
                ..view
            })
        });
        out.push_quad(
            bounds,
            Color::TRANSPARENT,
            border,
            opacity,
            QuadPaint {
                border_color: style.visual.border_color,
                corners,
                decoration,
            },
        );
    }
}

#[inline]
fn paint_node(
    tree: &UiTree,
    root: NodeId,
    id: NodeId,
    (style, bounds, text_bounds, opacity, visible, text_allowed): (
        &PaintStyle<'_>,
        Rect,
        Rect,
        f32,
        bool,
        bool,
    ),
    (text_cache, scale, root_font_size): (&mut TextLayoutCache, f32, f32),
    sample: Option<ProjectedBox>,
    (out, cache): (&mut DrawList, Option<&mut RichCache>),
) {
    if visible && paints_backdrop(tree, id, style.backdrop_blur) {
        out.push(DrawCmd::BackdropBlur {
            bounds,
            corners: style.corners,
            radius: style.backdrop_blur,
            opacity,
            saturation: tree.backdrop_saturation(id),
        });
    }
    if visible {
        paint_node_background(tree, id, style, bounds, opacity, out, cache);
    }
    let tint = || style.visual.tint.modulate_alpha(opacity);
    let paint_fallback = |out: &mut DrawList| {
        if visible
            && let Some(fill) = tree
                .texture_resource(id)
                .and_then(|resource| resource.fallback_color)
            && fill.a > 0.0
        {
            out.push_quad(
                bounds,
                fill,
                BorderWidths::default(),
                opacity,
                QuadPaint {
                    corners: style.corners,
                    ..Default::default()
                },
            );
        }
    };
    let kind = &tree.kinds[id];
    if text_allowed && let Some(content) = tree.text_content(id) {
        text_cache.paint(
            tree,
            root,
            (id, text_bounds, sample),
            (
                content,
                scale,
                root_font_size,
                sample.map_or_else(
                    || tree.clip_snap(root, Affine2d::IDENTITY),
                    |sample| sample.snap,
                ),
            ),
            opacity,
            out,
        );
        return;
    }
    match *kind {
        NodeKind::Box | NodeKind::Text(_) | NodeKind::RichText(_) => {}
        NodeKind::Icon(ref icon) => {
            let color = tree.node_foreground(id).modulate_alpha(opacity);
            if !icon.paths().is_empty()
                && color.a > 0.0
                && let Some(content) = tree.content_bounds(id)
                && content.width > 0.0
                && content.height > 0.0
            {
                let moving = sample.and_then(|sample| {
                    sample.glide.map(|glide| {
                        let fitted = |bounds| {
                            let content = tree.content_in_box(id, bounds);
                            let fit = icon.fit_rect(content);
                            let reflection = icon_reflection(tree, id, content);
                            (fit, reflection)
                        };
                        let reflect = |(fit, reflection): (Rect, Option<Affine2d>)| {
                            reflection.map_or(fit, |reflection| reflection.bounds(fit))
                        };
                        let local = fitted(sample.outer);
                        let edges = glide.rect(
                            reflect(local),
                            sample.endpoints.map(|bounds| reflect(fitted(bounds))),
                        );
                        (local, edges)
                    })
                });
                if let Some(((local, reflection), edges)) = moving {
                    if edges.width > 0.0
                        && edges.height > 0.0
                        && local.width > 0.0
                        && local.height > 0.0
                    {
                        let fit = reflection.map_or(local, |reflection| reflection.bounds(local));
                        let [sx, sy] = [edges.width / local.width, edges.height / local.height];
                        let map = Affine2d::from_cols(
                            [sx, 0.0],
                            [0.0, sy],
                            [edges.x - fit.x * sx, edges.y - fit.y * sy],
                        );
                        let map = reflection.map_or(map, |reflection| map.compose(reflection));
                        out.push_transform(map.matrix());
                        out.push_icon(icon, local, color);
                        out.push(PopTransform);
                    }
                } else {
                    let reflection = icon_reflection(tree, id, content);
                    if let Some(reflection) = reflection {
                        out.push_transform(reflection.matrix());
                    }
                    out.push_icon(icon, content, color);
                    if reflection.is_some() {
                        out.push(PopTransform);
                    }
                }
            }
        }
        NodeKind::Sprite {
            texture,
            mut uv,
            nine_slice,
        } => {
            let Some(texture) = tree.texture_for_paint(id, Some(texture)) else {
                paint_fallback(out);
                return;
            };
            let mirrored = mirror_rtl(tree, id);
            let fit = tree.sprite_fit(id);
            let mut paint = TexturePaint {
                corners: style.corners,
                nine_slice,
                nine_slice_style: tree.nine_slice_style(id),
                radial_fill: tree.sprite_radial_fill(id),
                sampling: tree.texture_sampling(id),
            };
            if let Some(region) = tree.resolved_atlas_region(id) {
                if let Some(atlas) = AtlasSpritePaint::new(region, bounds, fit, mirrored, paint) {
                    atlas.push(out, texture, tint());
                }
                return;
            }
            if mirrored {
                std::mem::swap(&mut uv.u0, &mut uv.u1);
                if let Some(insets) = &mut paint.nine_slice {
                    std::mem::swap(&mut insets.left, &mut insets.right);
                }
            }
            paint.nine_slice = paint.nine_slice.filter(|insets| {
                insets.to_array() != [0.0; 4] || paint.nine_slice_style != Default::default()
            });
            out.push_fitted_sprite(bounds, texture, uv, tint(), paint, fit);
        }
        NodeKind::Viewport { texture, uv, .. } => {
            if let Some(texture) = tree.texture_for_paint(id, texture) {
                if let Some((visible, uv)) = tree.viewport_paint_geometry(id, bounds, uv) {
                    out.push_external_texture_paint(
                        visible,
                        texture,
                        uv,
                        tint(),
                        TexturePaint {
                            corners: style.corners,
                            sampling: tree.texture_sampling(id),
                            ..TexturePaint::default()
                        },
                    );
                }
            } else {
                paint_fallback(out);
            }
        }
        NodeKind::RenderSlot { id } if visible => out.push(DrawCmd::RenderSlot { id, bounds }),
        NodeKind::Custom {
            material,
            vertex_count,
        } if material.0 != 0
            && tree
                .material_paint_leases
                .get(id)
                .is_none_or(|lease| lease.permits(material)) =>
        {
            let payload = tree
                .material_parameters
                .get(id)
                .map_or(&[][..], |p| &p.bytes[..usize::from(p.len)]);
            out.push_material(bounds, material, payload, opacity, vertex_count);
        }
        NodeKind::RenderSlot { .. } | NodeKind::Custom { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_render::{Color, QuadDecoration};

    fn painted_box(tree: &mut UiTree, parent: Option<NodeId>, background: Color) -> NodeId {
        let style = crate::NodeStyle::default().with(|style| style.background = background);
        let id = match parent {
            Some(parent) => tree.spawn_child(parent, NodeKind::Box, style).unwrap(),
            None => tree.spawn(NodeKind::Box, style),
        };
        tree.set_bounds(id, Rect::new(0.0, 0.0, 20.0, 20.0));
        id
    }

    #[test]
    fn icon_stroke_can_enter_the_clip_from_outside_its_content_box() {
        use crate::layout::Overflow;
        use fret_render::{GlyphRunSource, Icon, IconPath, IconStyle};

        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            crate::NodeStyle::default().with(|style| {
                style.overflow_x = Overflow::Clip;
                style.overflow_y = Overflow::Clip;
            }),
        );
        tree.set_bounds(root, Rect::new(0.0, 0.0, 20.0, 20.0));
        let icon = Icon::new([IconPath::new("M0 0V24", IconStyle::Stroke { width: 4.0 })]);
        let node = tree
            .spawn_child(
                root,
                NodeKind::Icon(icon),
                crate::NodeStyle::default().with(|style| {
                    style.text_color = Color::WHITE;
                }),
            )
            .unwrap();
        tree.set_bounds(node, Rect::new(20.25, 0.0, 12.0, 12.0));
        let mut text = TextLayoutCache::new();
        let mut cache = PaintCache::new();
        let mut list = DrawList::new();
        extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.5, &mut list);
        assert!(matches!(
            list.commands(),
            [
                DrawCmd::PushClip(_),
                DrawCmd::GlyphRun {
                    source: GlyphRunSource::Icon { .. },
                    ..
                },
                DrawCmd::PopClip,
            ]
        ));

        tree.set_bounds(node, Rect::new(24.0, 0.0, 12.0, 12.0));
        extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.5, &mut list);
        assert!(list.icons().is_empty());
    }

    #[test]
    fn paint_order_reuses_alternating_roots_and_refreshes_their_revisions_independently() {
        let mut tree = UiTree::new();
        let mut foreign = UiTree::new();
        let first = painted_box(&mut tree, None, Color::WHITE);
        let second = painted_box(&mut tree, None, Color::BLACK);
        let foreign_root = painted_box(&mut foreign, None, Color::BLACK);
        assert_eq!(first, foreign_root);

        let mut text = TextLayoutCache::new();
        let mut paint = PaintCache::new();
        let mut list = DrawList::new();
        let mut extract = |tree: &UiTree, root, paint: &mut PaintCache| {
            extract_draw_list_unobserved(tree, root, &mut text, paint, 1.0, &mut list);
            list.commands()
                .iter()
                .filter_map(|command| match command {
                    DrawCmd::SdfQuad { fill, .. } => Some(*fill),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let first_key = (tree.id(), first);
        let second_key = (tree.id(), second);
        let old_revision = Some(tree.paint_order_revision());
        assert_eq!(extract(&tree, first, &mut paint), [Color::WHITE]);
        let first_order = paint.orders[&first_key].nodes.as_ptr();
        assert_eq!(extract(&tree, second, &mut paint), [Color::BLACK]);
        let second_order = paint.orders[&second_key].nodes.as_ptr();
        assert_eq!(extract(&foreign, foreign_root, &mut paint), [Color::BLACK]);
        assert_eq!(extract(&tree, first, &mut paint), [Color::WHITE]);
        assert_eq!(extract(&tree, second, &mut paint), [Color::BLACK]);
        assert_eq!(paint.orders.len(), 3);
        assert_eq!(paint.orders[&first_key].nodes.as_ptr(), first_order);
        assert_eq!(paint.orders[&second_key].nodes.as_ptr(), second_order);

        let child = painted_box(&mut tree, Some(first), Color::BLACK);
        assert_eq!(
            extract(&tree, first, &mut paint),
            [Color::WHITE, Color::BLACK]
        );
        let revision = Some(tree.paint_order_revision());
        assert_ne!(revision, old_revision);
        assert_eq!(paint.orders[&first_key].revision, revision);
        assert_eq!(paint.orders[&second_key].revision, old_revision);
        assert_eq!(extract(&tree, second, &mut paint), [Color::BLACK]);
        assert_eq!(paint.orders[&second_key].revision, revision);

        let _ = tree.remove_subtree(child);
        assert_eq!(extract(&tree, first, &mut paint), [Color::WHITE]);
        let _ = tree.remove_subtree(first);
        assert!(extract(&tree, first, &mut paint).is_empty());
        assert!(!paint.orders.contains_key(&first_key));
    }

    #[test]
    fn invalid_shadow_and_ring_components_leave_finite_paint_bounds() {
        let style = crate::NodeStyle::default().with(|style| {
            style.decoration = Some(QuadDecoration {
                shadows: smallvec::smallvec![
                    fret_render::BoxShadow {
                        offset: [f32::INFINITY, 4.0],
                        spread: f32::NAN,
                        blur: 2.0,
                        color: Color::BLACK,
                        inset: false,
                    },
                    fret_render::BoxShadow {
                        offset: [-7.0, 1.0],
                        spread: -2.0,
                        blur: 2.0,
                        color: Color::WHITE,
                        inset: false,
                    },
                    fret_render::BoxShadow {
                        blur: 50.0,
                        color: Color::WHITE,
                        inset: true,
                        ..Default::default()
                    },
                ],
                ring_width: 2.0,
                ring_offset: f32::INFINITY,
                ring_color: Color::WHITE,
                ..Default::default()
            });
        });
        let mut tree = UiTree::new();
        let id = tree.spawn(NodeKind::Box, style);
        assert_eq!(quad_outset(&PaintStyle::new(&tree, id)), 13.0);
    }
}
