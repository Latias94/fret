use std::ops::Range;

use fret_render::{Color, DrawCmd, DrawList, FontScope, Rect};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{PaintDamage, PaintKey, PaintNode, SubtreeMissReason};
use crate::{NodeId, PseudoState, SurfaceMapping, UiTree, spatial::PixelGrid};

mod inputs;
mod replay;
pub(super) use inputs::{Probe, ProbeContext};
pub(super) use replay::{Capture, RichCache};

const MIN_NODES: usize = 8;
const MAX_NODES: usize = 256;
const MAX_SURFACE_NODES: usize = 16_384;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct FrameInputs {
    order: u64,
    layout: u64,
    mapping: Option<SurfaceMapping>,
    grid: Option<[u32; 3]>,
    scale: u32,
    fonts: FontScope,
    flags: [bool; 2],
}

impl FrameInputs {
    pub(super) fn new(
        tree: &UiTree,
        root: NodeId,
        mapping: Option<SurfaceMapping>,
        grid: Option<PixelGrid>,
        scale: f32,
        fonts: FontScope,
        flags: [bool; 2],
    ) -> Self {
        Self {
            order: tree.paint_order_revision(),
            layout: tree.surface_geometry_revision(root),
            mapping,
            grid: grid.map(|(grid_scale, [x, y])| [grid_scale, x, y].map(f32::to_bits)),
            scale: scale.to_bits(),
            fonts,
            flags,
        }
    }

    fn miss(self, previous: Self) -> Option<SubtreeMissReason> {
        if self.order != previous.order {
            Some(SubtreeMissReason::DirtyOrder)
        } else if (self.scale, self.mapping, self.grid)
            != (previous.scale, previous.mapping, previous.grid)
        {
            Some(SubtreeMissReason::ScaleOrSurfaceChanged)
        } else if self.fonts != previous.fonts {
            Some(SubtreeMissReason::FontScopeChanged)
        } else if self.layout != previous.layout || self.flags[0] != previous.flags[0] {
            Some(SubtreeMissReason::DirtyLayout)
        } else if self.flags != previous.flags {
            Some(SubtreeMissReason::DirtyPaint)
        } else {
            None
        }
    }
}

/// A bounded set of disjoint subtrees in one `(TreeId, root)` paint order.
///
/// Only admitted plain-box slices occupy the flat arenas, with room for one command per node.
/// A dirty subtree overwrites its own slice, not its siblings' or a growing append log.
#[derive(Debug, Default)]
pub(super) struct SubtreeCache {
    inputs: Option<FrameInputs>,
    invalidated: Option<SubtreeMissReason>,
    slices: FxHashMap<usize, Slice>,
    samples: Vec<BoxSample>,
    commands: Vec<DrawCmd>,
    pub(super) rich: RichCache,
}

#[derive(Debug, Clone, Copy, Default)]
struct BoxSample {
    bounds: Rect,
    fill: Color,
    pseudo: PseudoState,
}

#[derive(Debug, Clone, Copy)]
struct Slice {
    anchor: [u32; 2],
    origin: Option<[u32; 2]>,
    offset: usize,
    count: Option<usize>,
}

pub(super) enum Outcome {
    Hit,
    Rebuilt(SubtreeMissReason),
    Unsupported,
}

impl BoxSample {
    fn sample(tree: &UiTree, node: PaintNode) -> Option<Self> {
        let id = node.id;
        let styles = &tree.styles;
        let flags = styles.flags[id];
        let visual = &styles.visual[id];
        if tree.kinds.get(id).is_some()
            || flags.opacity != 1.0
            || flags.isolation != fret_render::Isolation::Auto
            || flags.blend_mode != fret_render::BlendMode::SrcOver
            || node.has_children && styles.clip_axes(id) != [false; 2]
            || visual.border_color.a != 0.0
            || visual.border_width != 0.0
            || visual.corners != Default::default()
            || styles.has_border_color_overrides(id)
            || styles.preserves_pixel_edges(id)
            || tree.themed_background(id) != Default::default()
            || tree.text_content(id).is_some()
            || tree.portal_host(id).is_some()
            || tree.exit_snapshot_portal_space(id).is_some()
            || tree.exit_snapshot_bounds(id).is_some()
        {
            return None;
        }
        Some(Self {
            bounds: tree.local_bounds(id)?,
            fill: visual.background,
            pseudo: tree.pseudo_state(id),
        })
    }

    fn difference(self, other: Self) -> Option<SubtreeMissReason> {
        let rect = |Rect {
                        x,
                        y,
                        width,
                        height,
                    }| [x, y, width, height].map(f32::to_bits);
        if rect(self.bounds) != rect(other.bounds) {
            Some(SubtreeMissReason::DirtyLayout)
        } else if self.pseudo != other.pseudo
            || self.fill.to_array().map(f32::to_bits) != other.fill.to_array().map(f32::to_bits)
        {
            Some(SubtreeMissReason::DirtyPaint)
        } else {
            None
        }
    }

    fn draws(self) -> bool {
        self.bounds.width > 0.0 && self.bounds.height > 0.0 && self.fill.a > 0.0
    }
}

impl SubtreeCache {
    pub(super) fn select(nodes: &mut [PaintNode]) {
        if nodes.len() > MAX_SURFACE_NODES {
            return;
        }
        let mut start = 0;
        while let Some(node) = nodes.get_mut(start) {
            if (MIN_NODES..=MAX_NODES).contains(&(node.end - start)) {
                node.cache_candidate = true;
                start = node.end;
            } else {
                start += 1;
            }
        }
    }

    pub(super) fn begin(&mut self, inputs: FrameInputs) {
        self.invalidated = self
            .inputs
            .replace(inputs)
            .map_or(Some(SubtreeMissReason::FirstExtraction), |previous| {
                inputs.miss(previous)
            });
        if self.invalidated.is_some() {
            self.slices.clear();
            self.samples.clear();
            self.commands.clear();
            self.rich.invalidate();
        }
    }

    pub(super) fn end_frame(&mut self) {
        if self.invalidated.is_some() {
            self.rich.recycle_invalid();
        }
    }

    pub(super) fn initial_reason(&self) -> SubtreeMissReason {
        self.invalidated
            .unwrap_or(SubtreeMissReason::FirstExtraction)
    }

    pub(super) fn emit(
        &mut self,
        tree: &UiTree,
        order: &[PaintNode],
        range: Range<usize>,
        origin: Option<[f32; 2]>,
        out: &mut DrawList,
        damage: Option<&mut PaintDamage>,
    ) -> Outcome {
        let start = range.start;
        let nodes = &order[range.clone()];
        let Some(anchor) = nodes[0]
            .rect(tree, origin)
            .map(|rect| [rect.x, rect.y].map(f32::to_bits))
        else {
            return Outcome::Unsupported;
        };
        let origin_bits = origin.map(|origin| origin.map(f32::to_bits));
        let previous = self.slices.get(&start).copied();
        let reason =
            if let Some((slice, count)) = previous.and_then(|slice| Some((slice, slice.count?))) {
                if (slice.anchor, slice.origin) != (anchor, origin_bits) {
                    SubtreeMissReason::DirtyLayout
                } else {
                    match validate(
                        tree,
                        nodes,
                        &self.samples[slice.offset..slice.offset + nodes.len()],
                    ) {
                        Ok(()) => {
                            self.emit_slice(out, damage, nodes, slice.offset, count);
                            return Outcome::Hit;
                        }
                        Err(reason) => reason,
                    }
                }
            } else {
                previous.map_or_else(|| self.initial_reason(), |_| SubtreeMissReason::DirtyPaint)
            };
        let mut sampled = SmallVec::<[(BoxSample, Rect); MAX_NODES]>::new();
        if reason == SubtreeMissReason::UnsupportedFeature
            || walk_shapes(tree, nodes, origin, |sample, bounds| {
                sampled.push((sample, bounds))
            })
            .is_none()
        {
            if let Some(slice) = self.slices.get_mut(&start) {
                slice.count = None;
            }
            return Outcome::Unsupported;
        }
        let offset = previous.map_or(self.samples.len(), |slice| slice.offset);
        let end = offset + nodes.len();
        if end > self.samples.len() {
            self.samples.resize(end, BoxSample::default());
            self.commands.resize(end, DrawCmd::PopTransform);
        }
        let mut cursor = offset;
        for (stored, (sample, bounds)) in self.samples[offset..end]
            .iter_mut()
            .zip(sampled.iter().copied())
        {
            *stored = sample;
            if sample.draws() {
                self.commands[cursor] = DrawCmd::SdfQuad {
                    bounds,
                    fill: sample.fill,
                    border_width: Default::default(),
                    paint: None,
                    opacity: 1.0,
                };
                cursor += 1;
            }
        }
        let count = cursor - offset;
        self.slices.insert(
            start,
            Slice {
                anchor,
                origin: origin_bits,
                offset,
                count: Some(count),
            },
        );
        self.emit_slice(out, damage, nodes, offset, count);
        Outcome::Rebuilt(reason)
    }

    fn emit_slice(
        &self,
        out: &mut DrawList,
        damage: Option<&mut PaintDamage>,
        nodes: &[PaintNode],
        offset: usize,
        count: usize,
    ) {
        if let Some(damage) = damage {
            let mut end = out.commands().len();
            for (node, sample) in nodes.iter().zip(&self.samples[offset..]) {
                end += usize::from(sample.draws());
                damage.mark_at(PaintKey::Node(node.id), end);
            }
        }
        out.extend_commands(self.commands[offset..offset + count].iter().cloned());
    }
}

/// With no persistent general paint revision, trust exact live inputs, not the dirty queue.
/// A host may clear that queue or alternate surfaces without extracting this subtree.
/// The bounded probe replaces the general paint walk on a hit; it never validates unrelated nodes.
fn validate(
    tree: &UiTree,
    nodes: &[PaintNode],
    samples: &[BoxSample],
) -> Result<(), SubtreeMissReason> {
    for (&node, &previous) in nodes.iter().zip(samples) {
        let current = BoxSample::sample(tree, node).ok_or(SubtreeMissReason::UnsupportedFeature)?;
        if let Some(reason) = previous.difference(current) {
            return Err(reason);
        }
    }
    Ok(())
}

fn walk_shapes(
    tree: &UiTree,
    nodes: &[PaintNode],
    mut origin: Option<[f32; 2]>,
    mut visit: impl FnMut(BoxSample, Rect),
) -> Option<()> {
    let order_start = nodes[0].end - nodes.len();
    let mut ancestors = SmallVec::<[(usize, Option<[f32; 2]>); MAX_NODES]>::new();
    for (index, &node) in nodes.iter().enumerate() {
        while let Some(&(_, parent)) = ancestors
            .last()
            .filter(|&&(end, _)| end == index + order_start)
        {
            origin = parent;
            let _ = ancestors.pop();
        }
        let sample = BoxSample::sample(tree, node)?;
        let bounds = node.rect(tree, origin)?;
        visit(sample, bounds);
        let next = Some([bounds.x, bounds.y]);
        if index + order_start + 1 < node.end && next != origin {
            ancestors.push((node.end, origin));
            origin = next;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        NodeKind, NodeStyle,
        paint::{PaintCache, extract_draw_list_unobserved},
        text::TextLayoutCache,
    };
    use fret_render::{Icon, IconPath, IconStyle};

    #[test]
    fn plain_arenas_reserve_only_for_admitted_subtrees() {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let mut child = |parent, kind| {
            let node = tree
                .spawn_child(parent, kind, NodeStyle::default())
                .unwrap();
            tree.node_mut(node)
                .unwrap()
                .set_bounds(Rect::new(0.0, 0.0, 24.0, 24.0))
                .unwrap();
            node
        };
        let branch = child(root, NodeKind::Box);
        for _ in 0..MIN_NODES - 2 {
            child(branch, NodeKind::Box);
        }
        let icon = child(
            branch,
            NodeKind::Icon(Icon::new([IconPath::new("M0 0H24V24Z", IconStyle::Fill)])),
        );
        for _ in 0..MAX_NODES {
            child(root, NodeKind::Box);
        }
        tree.node_mut(root)
            .unwrap()
            .set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0))
            .unwrap();

        let (mut cache, mut text, mut list) =
            (PaintCache::new(), TextLayoutCache::new(), DrawList::new());
        extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.0, &mut list);
        let order = &cache.orders[&(tree.id(), root)];
        assert!(order.nodes.len() > MAX_NODES);
        assert_eq!(
            order
                .nodes
                .iter()
                .filter(|node| node.cache_candidate)
                .count(),
            1
        );
        assert_eq!(order.subtrees.samples.capacity(), 0);
        assert_eq!(order.subtrees.commands.capacity(), 0);

        tree.node_mut(icon)
            .unwrap()
            .set_kind(NodeKind::Box)
            .unwrap();
        extract_draw_list_unobserved(&tree, root, &mut text, &mut cache, 1.0, &mut list);
        let plain = &cache.orders[&(tree.id(), root)].subtrees;
        assert_eq!(plain.slices.len(), 1);
        assert_eq!(plain.samples.len(), MIN_NODES);
        assert_eq!(plain.commands.len(), MIN_NODES);
    }
}
