//! Extracts surface-local paint commands from retained nodes and cached text layout.

use std::cmp::Reverse;

use fret_render::DrawCmd::{PopClip, PopLayer, PopTransform, PushClip, PushLayer};
use fret_render::{
    Affine2d, BlendMode, BorderWidths, ClipShape, Corners, DrawCmd, DrawList, Isolation,
    QuadDecoration, QuadPaint, Rect, TexturePaint,
};

use crate::behaviors::LayerKind;
use crate::semantics::SemanticsFlags;
use crate::text::TextLayoutCache;
use crate::tree::{accessors, style::VisualStyle};
use crate::{NodeId, NodeKind, UiTree};

mod isolation;
use isolation::Footprints;

#[derive(Debug)]
enum Visit {
    Node(NodeId, (i32, usize)),
    Exit(usize),
}

#[derive(Debug, Default)]
pub(crate) struct PaintScratch {
    root: Option<NodeId>,
    stack: Vec<Visit>,
    order: Vec<PaintNode>,
    scopes: Vec<PaintScope>,
    footprints: Footprints,
}

#[derive(Debug)]
struct PaintScope {
    end: usize,
    pops: [bool; 4],
    parent: PaintContext,
}

#[derive(Debug, Default, Clone, Copy)]
struct PaintContext {
    opacity: f32,
    clip: Option<Rect>,
    transformed: bool,
    offset: [f32; 2],
}

// A node, its subtree's exclusive end, and whether its child scope clips.
type PaintNode = (NodeId, usize, Option<[bool; 2]>);

impl PaintScratch {
    accessors! {
        pub fn invalidate_order(&mut self) -> () = self.root = None;
    }

    fn build_order(&mut self, tree: &UiTree, root: NodeId) {
        if self.root == Some(root) {
            return;
        }

        self.stack.clear();
        self.order.clear();
        self.root = Some(root);
        if tree.has_presentation_flag(root, SemanticsFlags::HIDDEN) {
            return;
        }
        let overlays = tree
            .surface_layers(root)
            .rev()
            .map(|layer| layer.root)
            .filter(|&id| id != root);
        self.stack
            .extend(overlays.chain([root]).map(|id| Visit::Node(id, (0, 0))));
        while let Some(visit) = self.stack.pop() {
            let id = match visit {
                Visit::Node(id, _) => id,
                Visit::Exit(start) => {
                    self.order[start].1 = self.order.len();
                    continue;
                }
            };
            let style = tree.styles.flags[id];
            if tree.availability_flags(id).contains(SemanticsFlags::HIDDEN) {
                continue;
            }
            let start = self.order.len();
            let children_clip = (!tree.children(id).is_empty()).then(|| style.clip_axes());
            self.order.push((id, start + 1, children_clip));
            if children_clip.is_none() {
                continue;
            }
            self.stack.push(Visit::Exit(start));
            let start = self.stack.len();
            let mut previous_z = i32::MAX;
            let mut sorted = true;
            let children = tree.inline_children(id).rev().enumerate();
            self.stack.extend(children.map(|(sibling, child)| {
                let z = tree.styles.flags[child].z_index;
                sorted &= z <= std::mem::replace(&mut previous_z, z);
                Visit::Node(child, (z, sibling))
            }));
            if !sorted {
                self.stack[start..].sort_unstable_by_key(|visit| match *visit {
                    Visit::Node(_, (z, sibling)) => (Reverse(z), sibling),
                    Visit::Exit(_) => unreachable!("sorting only siblings"),
                });
            }
        }
    }
}

/// Rebuilds the visible command stream using the layout already computed for `root`.
/// Sibling subtrees paint in ascending `z_index`, with insertion order breaking ties.
/// Topology and style mutations invalidate paint order. Bounds, colors and glyphs use the
/// current node data, with draw-list capacity and cached glyph runs reused across frames.
pub fn extract_draw_list(
    tree: &UiTree,
    root: NodeId,
    text_cache: &mut TextLayoutCache,
    scale_factor: f32,
    out: &mut DrawList,
) {
    extract_draw_list_unobserved(tree, root, text_cache, scale_factor, out);
    tree.observe_frame(out);
}

/// Extracts the same commands as [`extract_draw_list`] without observing the frame or
/// draining pending frame statistics.
pub fn extract_draw_list_unobserved(
    tree: &UiTree,
    root: NodeId,
    text_cache: &mut TextLayoutCache,
    scale_factor: f32,
    out: &mut DrawList,
) {
    out.clear();
    text_cache.bind_tree(tree, scale_factor);
    out.set_font_scope(text_cache.font_scope());
    if tree.kind(root).is_none() {
        return;
    }
    let mut scratch = tree
        .paint_scratch
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    scratch.scopes.clear();
    scratch.footprints.clear();
    scratch.build_order(tree, root);
    let PaintScratch {
        order,
        scopes,
        footprints,
        ..
    } = &mut *scratch;
    let has_transforms = tree.has_visual_transforms();
    let mut ctx = PaintContext {
        opacity: 1.0,
        ..PaintContext::default()
    };
    let mut pruned_clip = false;
    let mut index = 0;
    loop {
        while let Some(scope) = scopes.pop_if(|scope| scope.end == index) {
            ctx = scope.parent;
            let commands = [PopTransform, PopClip, PopLayer, PopTransform]
                .into_iter()
                .zip(scope.pops);
            out.extend_commands(commands.filter_map(|(cmd, pop)| pop.then_some(cmd)));
        }
        let Some(&(id, end, children_clip)) = order.get(index) else {
            break;
        };
        index += 1;
        let flags = tree.styles.flags[id];
        let opacity = ctx.opacity * paint_opacity(flags.opacity);
        let bounds = tree.bounds[id];
        let clip_axes = children_clip.unwrap_or([false; 2]);
        if opacity == 0.0 || empty_clip(bounds, clip_axes) {
            index = end;
            continue;
        }
        let style = PaintStyle::new(tree, id);
        let local = has_transforms.then(|| tree.local_affine(id)).flatten();
        let active_clip = ctx.clip.filter(|_| !ctx.transformed && local.is_none());
        let mut branch = children_clip.is_some();
        let mut descendant_clip = active_clip;
        let mut child_clip = None;
        if clip_axes != [false; 2] {
            let shape = overflow_clip(bounds, style.visual.corners, clip_axes);
            let scissor = shape.bounds.translated(ctx.offset);
            descendant_clip = active_clip.map_or(Some(scissor), |clip| clip.intersection(scissor));
            if descendant_clip.is_some() {
                child_clip = Some(shape);
            } else {
                pruned_clip = true;
                branch = false;
                index = end;
            }
        }
        let scroll = (has_transforms && branch)
            .then(|| tree.visual_scroll_offset(id))
            .filter(|v| *v != [0.0; 2]);
        let [x, y] = scroll.unwrap_or_default();
        let child_offset = [ctx.offset[0] - x, ctx.offset[1] - y];
        let isolated = flags.isolation == Isolation::Isolate
            || flags.blend_mode != BlendMode::SrcOver
            || opacity < 1.0
                && footprints.overlap(
                    tree,
                    order,
                    id,
                    index..end,
                    has_transforms,
                    [(active_clip, ctx.offset), (descendant_clip, child_offset)],
                );

        if let Some(local) = local {
            out.push_transform(local.matrix());
        }
        let opacity = if isolated {
            out.push(PushLayer {
                opacity,
                blend_mode: flags.blend_mode,
                bounds,
            });
            1.0
        } else {
            opacity
        };
        let drawable = bounds.width > 0.0 && bounds.height > 0.0;
        let visible = drawable
            && active_clip.is_none_or(|clip| {
                let surface = bounds.translated(ctx.offset);
                clip.intersection(surface).is_some()
                    || clip
                        .intersection(surface.outset(style.border.sanitized(), quad_outset(&style)))
                        .is_some()
            });
        let hidden_text = !visible && drawable && tree.kinds[id].text_content().is_some();
        if visible
            || hidden_text
                && active_clip.is_none_or(|clip| {
                    text_cache.may_paint(tree, id, ctx.offset, clip, scale_factor)
                })
        {
            let text = (&mut *text_cache, scale_factor);
            paint_node(
                tree,
                root,
                id,
                (&style, bounds, opacity, visible),
                text,
                out,
            );
        } else {
            pruned_clip |= hidden_text;
        }
        if let Some(child_clip) = child_clip {
            out.push(PushClip(child_clip));
        }
        if let Some(scroll) = scroll {
            let translation = Affine2d::translation(scroll.map(|v| -v));
            out.push_transform(translation.matrix());
        }
        let pops = [
            scroll.is_some(),
            child_clip.is_some(),
            isolated,
            local.is_some(),
        ];
        if pops != [false; 4] || (branch && opacity != ctx.opacity) {
            scopes.push(PaintScope {
                end,
                pops,
                parent: ctx,
            });
            ctx.opacity = opacity;
            if child_clip.is_some() {
                ctx.clip = descendant_clip;
            }
            ctx.transformed |= local.is_some();
            ctx.offset = child_offset;
        }
    }
    if pruned_clip {
        text_cache.refresh_focused_editor(tree, root);
    }
}

pub(crate) fn overflow_clip(bounds: Rect, corners: Corners, axes: [bool; 2]) -> ClipShape {
    let bounds = crate::layout::scroll::clip_rect(bounds, axes);
    if axes == [true; 2] {
        ClipShape::new(bounds, corners)
    } else {
        ClipShape::rect(bounds)
    }
}

fn paint_opacity(opacity: f32) -> f32 {
    0.0_f32.max(opacity).min(1.0)
}

fn empty_clip(bounds: Rect, [x, y]: [bool; 2]) -> bool {
    x && bounds.width <= 0.0 || y && bounds.height <= 0.0
}

struct PaintStyle<'a> {
    visual: &'a VisualStyle,
    border: BorderWidths,
    decoration: Option<&'a QuadDecoration>,
    shadow_blur: f32,
    backdrop_blur: f32,
}

impl<'a> PaintStyle<'a> {
    fn new(tree: &'a UiTree, id: NodeId) -> Self {
        let styles = &tree.styles;
        Self {
            visual: &styles.visual[id],
            border: styles.painted_border(id),
            decoration: styles.decorations.get(id),
            shadow_blur: styles.shadow_blurs.get(id).copied().unwrap_or_default(),
            backdrop_blur: styles.backdrop_blurs.get(id).copied().unwrap_or_default(),
        }
    }
}

fn quad_shadow(style: &PaintStyle<'_>) -> f32 {
    let blur = style.shadow_blur;
    if blur.is_finite() { blur } else { 0.0 }
}

fn paints_quad(style: &PaintStyle<'_>, blur: f32) -> bool {
    style.visual.background.a > 0.0
        || style.visual.border_color.a > 0.0
        || blur != 0.0
        || style
            .decoration
            .is_some_and(|decoration| *decoration != Default::default())
}

fn paints_backdrop(tree: &UiTree, id: NodeId, radius: f32) -> bool {
    radius.is_finite()
        && radius > 0.0
        && tree.layers().layer(id).is_some_and(|layer| {
            matches!(
                layer.kind,
                LayerKind::Popover | LayerKind::Menu | LayerKind::Modal
            )
        })
}

fn quad_outset(style: &PaintStyle<'_>) -> f32 {
    let blur = quad_shadow(style);
    // Include the one-pixel contact band and the edge coverage of an outer shadow.
    let mut shadow = if blur > 0.0 { 3.0 * blur + 3.0 } else { 0.0 };
    if let Some(decoration) = style.decoration {
        let finite = |value: f32| if value.is_finite() { value } else { 0.0 };
        let spread = finite(decoration.shadow_spread);
        let [x, y] = decoration.shadow_offset.map(finite);
        if blur >= 0.0 && (spread != 0.0 || x != 0.0 || y != 0.0) {
            shadow = shadow.max(3.0) + spread.max(0.0) + x.abs().max(y.abs());
        }
        let ring_width = finite(decoration.ring_width);
        if decoration.ring_color.a > 0.0 && ring_width > 0.0 {
            shadow = shadow.max(finite(decoration.ring_offset).max(0.0) + ring_width + 1.0);
        }
    }
    shadow.min(f32::MAX / 4.0)
}

#[inline]
fn paint_node(
    tree: &UiTree,
    root: NodeId,
    id: NodeId,
    (style, bounds, opacity, visible): (&PaintStyle<'_>, Rect, f32, bool),
    (text_cache, scale): (&mut TextLayoutCache, f32),
    out: &mut DrawList,
) {
    if visible && paints_backdrop(tree, id, style.backdrop_blur) {
        out.push(DrawCmd::BackdropBlur {
            bounds,
            corners: style.visual.corners,
            radius: style.backdrop_blur,
            opacity,
        });
    }
    let blur = quad_shadow(style);
    if visible && paints_quad(style, blur) {
        let decoration = style.decoration.map(|&data| out.push_decoration(data));
        out.push_quad(
            bounds,
            style.visual.background,
            style.border.sanitized(),
            opacity,
            QuadPaint {
                border_color: style.visual.border_color,
                corners: style.visual.corners,
                shadow_blur: blur,
                decoration,
            },
        );
    }
    let tint = || style.visual.tint.modulate_alpha(opacity);
    let kind = &tree.kinds[id];
    if let Some(content) = kind.text_content() {
        text_cache.paint(tree, root, id, (content, scale), opacity, out);
        return;
    }
    match *kind {
        NodeKind::Box | NodeKind::Text(_) | NodeKind::RichText(_) => {}
        NodeKind::Icon(ref icon) => {
            let color = style.visual.text_color.modulate_alpha(opacity);
            if color.a > 0.0
                && let Some(content) = tree.content_bounds(id)
                && content.width > 0.0
                && content.height > 0.0
            {
                out.push_icon(icon, content, color);
            }
        }
        NodeKind::Sprite {
            texture,
            uv,
            nine_slice,
        } => out.push_sprite(
            bounds,
            texture,
            uv,
            tint(),
            TexturePaint {
                corners: style.visual.corners,
                nine_slice,
            },
        ),
        NodeKind::Viewport { texture, uv, .. } => out.push_external_texture(
            tree.viewport_content_rect(id).unwrap_or(bounds),
            texture,
            uv,
            tint(),
            style.visual.corners,
        ),
        NodeKind::Custom {
            material,
            vertex_count,
        } => {
            let payload = tree
                .material_parameters
                .get(id)
                .map_or(&[][..], |p| &p.bytes[..usize::from(p.len)]);
            out.push_material(bounds, material, payload, opacity, vertex_count);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_render::{Color, QuadDecoration};

    #[test]
    fn invalid_shadow_and_ring_components_leave_finite_paint_bounds() {
        let style = crate::NodeStyle::default().with(|style| {
            style.shadow_blur = 2.0;
            style.decoration = Some(QuadDecoration {
                shadow_offset: [f32::INFINITY, 4.0],
                shadow_spread: f32::NAN,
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
