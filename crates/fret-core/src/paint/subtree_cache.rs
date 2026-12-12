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
/// The flat arenas address a node by its order index, valid only for this order revision.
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
    count: usize,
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
            self.rich
                .invalidate(self.invalidated == Some(SubtreeMissReason::DirtyOrder));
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
        let reason = if let Some(slice) = self.slices.get(&start) {
            if (slice.anchor, slice.origin) != (anchor, origin_bits) {
                SubtreeMissReason::DirtyLayout
            } else {
                match validate(tree, nodes, &self.samples[range.clone()]) {
                    Ok(()) => {
                        self.emit_slice(out, damage, nodes, start, slice.count);
                        return Outcome::Hit;
                    }
                    Err(reason) => reason,
                }
            }
        } else {
            self.initial_reason()
        };
        if reason == SubtreeMissReason::UnsupportedFeature {
            self.slices.remove(&start);
            return Outcome::Unsupported;
        }
        let count = {
            let mut cursor = start;
            self.samples.resize(order.len(), BoxSample::default());
            self.commands.resize(order.len(), DrawCmd::PopTransform);
            let result = walk_shapes(tree, nodes, origin, |index, sample, bounds| {
                self.samples[start + index] = sample;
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
            });
            if result.is_none() {
                self.slices.remove(&start);
                return Outcome::Unsupported;
            }
            cursor - start
        };
        self.slices.insert(
            start,
            Slice {
                anchor,
                origin: origin_bits,
                count,
            },
        );
        self.emit_slice(out, damage, nodes, start, count);
        Outcome::Rebuilt(reason)
    }

    fn emit_slice(
        &self,
        out: &mut DrawList,
        damage: Option<&mut PaintDamage>,
        nodes: &[PaintNode],
        start: usize,
        count: usize,
    ) {
        if let Some(damage) = damage {
            let mut end = out.commands().len();
            for (node, sample) in nodes.iter().zip(&self.samples[start..]) {
                end += usize::from(sample.draws());
                damage.mark_at(PaintKey::Node(node.id), end);
            }
        }
        out.extend_commands(self.commands[start..start + count].iter().cloned());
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
    mut visit: impl FnMut(usize, BoxSample, Rect),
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
        visit(index, sample, bounds);
        let next = Some([bounds.x, bounds.y]);
        if index + order_start + 1 < node.end && next != origin {
            ancestors.push((node.end, origin));
            origin = next;
        }
    }
    Some(())
}
