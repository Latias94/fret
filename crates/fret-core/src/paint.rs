//! Extracts surface-local paint commands from retained nodes and cached text layout.

use std::cmp::Reverse;

use fret_render::DrawCmd::{PopClip, PopTransform, PushClip, PushTransform};
use fret_render::{Affine2d, ClipShape, Corners, DrawCmd, DrawList, Rect};

use crate::semantics::SemanticsFlags;
use crate::text::TextLayoutCache;
use crate::tree::accessors;
use crate::{NodeId, NodeKind, NodeStyle, UiTree};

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
}

#[derive(Debug)]
struct PaintScope {
    end: usize,
    pops: [bool; 3],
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
            let style = &tree.styles[id];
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
                let z = tree.styles[child].z_index;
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
    scratch.build_order(tree, root);
    let PaintScratch { order, scopes, .. } = &mut *scratch;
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
            let commands = [PopTransform, PopClip, PopTransform]
                .into_iter()
                .zip(scope.pops);
            out.extend_commands(commands.filter_map(|(cmd, pop)| pop.then_some(cmd)));
        }
        let Some(&(id, end, children_clip)) = order.get(index) else {
            break;
        };
        index += 1;
        let style = &tree.styles[id];
        let opacity = ctx.opacity * 0.0_f32.max(style.opacity).min(1.0);
        let bounds = tree.bounds[id];
        let drawable = bounds.width > 0.0 && bounds.height > 0.0;
        let clip_axes = children_clip.unwrap_or([false; 2]);
        let clip = clip_axes.into_iter().any(|axis| axis);
        let child_clip = overflow_clip(bounds, style.corners, clip_axes);
        if opacity == 0.0
            || clip_axes[0] && bounds.width <= 0.0
            || clip_axes[1] && bounds.height <= 0.0
        {
            index = end;
            continue;
        }
        let local = has_transforms.then(|| tree.local_affine(id)).flatten();
        let active_clip = ctx.clip.filter(|_| !ctx.transformed && local.is_none());
        let surface = bounds.translated(ctx.offset);
        let intersection = active_clip.and_then(|clip| clip.intersection(surface));
        if let Some(local) = local {
            out.push(PushTransform(local.matrix()));
        }
        let visible = drawable
            && (intersection.is_some()
                || active_clip.is_none_or(|clip| {
                    expanded_bounds(surface, style).intersection(clip).is_some()
                }));
        let text = drawable && tree.kinds[id].text_content().is_some();
        if visible
            || text
                && active_clip.is_none_or(|clip| {
                    text_cache.may_paint(tree, id, ctx.offset, clip, scale_factor)
                })
        {
            let text = (&mut *text_cache, scale_factor);
            paint_node(tree, root, id, (style, bounds, opacity, visible), text, out);
        } else {
            pruned_clip |= text;
        }
        if clip {
            let scissor = child_clip.bounds.translated(ctx.offset);
            if active_clip.is_some_and(|current| current.intersection(scissor).is_none()) {
                pruned_clip = true;
                index = end;
                continue;
            }
            out.push(PushClip(child_clip));
        }
        let branch = children_clip.is_some();
        let scroll = (has_transforms && branch)
            .then(|| tree.visual_scroll_offset(id))
            .filter(|v| *v != [0.0; 2]);
        if let Some(scroll) = scroll {
            let translation = Affine2d::translation(scroll.map(|v| -v));
            out.push(PushTransform(translation.matrix()));
        }
        let pops = [scroll.is_some(), clip, local.is_some()];
        if pops != [false; 3] || (branch && opacity != ctx.opacity) {
            scopes.push(PaintScope {
                end,
                pops,
                parent: ctx,
            });
            ctx.opacity = opacity;
            if clip {
                let scissor = child_clip.bounds.translated(ctx.offset);
                ctx.clip = active_clip
                    .and_then(|parent| parent.intersection(scissor))
                    .or(Some(scissor));
            }
            ctx.transformed |= local.is_some();
            let [x, y] = scroll.unwrap_or_default();
            ctx.offset = [ctx.offset[0] - x, ctx.offset[1] - y];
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

fn expanded_bounds(bounds: Rect, style: &NodeStyle) -> Rect {
    let mut shadow = 3.0 * style.shadow_blur.max(0.0);
    if let Some(decoration) = &style.decoration {
        if style.shadow_blur > 0.0
            || decoration.shadow_spread != 0.0
            || decoration.shadow_offset != [0.0; 2]
        {
            shadow += 3.0
                + 0.0_f32.max(decoration.shadow_spread)
                + decoration.shadow_offset[0]
                    .abs()
                    .max(decoration.shadow_offset[1].abs());
        }
        if decoration.ring_color.a > 0.0 && decoration.ring_width > 0.0 {
            shadow = shadow.max(decoration.ring_offset.max(0.0) + decoration.ring_width + 1.0);
        }
    }
    bounds.outset(style.painted_border(), shadow)
}

#[inline]
fn paint_node(
    tree: &UiTree,
    root: NodeId,
    id: NodeId,
    (style, bounds, opacity, visible): (&NodeStyle, Rect, f32, bool),
    (text_cache, scale): (&mut TextLayoutCache, f32),
    out: &mut DrawList,
) {
    use crate::behaviors::LayerKind;
    if visible
        && style.backdrop_blur.is_finite()
        && style.backdrop_blur > 0.0
        && tree.layers().layer(id).is_some_and(|layer| {
            matches!(
                layer.kind,
                LayerKind::Popover | LayerKind::Menu | LayerKind::Modal
            )
        })
    {
        out.push(DrawCmd::BackdropBlur {
            bounds,
            corners: style.corners,
            radius: style.backdrop_blur,
        });
    }
    let decoration = style.decoration.as_deref().copied().unwrap_or_default();
    let blur = style.shadow_blur;
    let shadow = blur != 0.0 && blur.is_finite();
    if visible
        && (style.background.a > 0.0
            || style.border_color.a > 0.0
            || shadow
            || decoration != Default::default())
    {
        out.push(DrawCmd::SdfQuad {
            bounds,
            fill: style.background.modulate_alpha(opacity),
            border_color: style.border_color.modulate_alpha(opacity),
            border_width: style.painted_border(),
            corners: style.corners,
            shadow_blur: if shadow { blur } else { 0.0 },
            decoration,
            opacity,
        });
    }
    let tint = || style.tint.modulate_alpha(opacity);
    let kind = &tree.kinds[id];
    if let Some(content) = kind.text_content() {
        text_cache.paint(tree, root, id, (content, scale), opacity, out);
        return;
    }
    let command = match *kind {
        NodeKind::Box | NodeKind::Text(_) | NodeKind::RichText(_) => return,
        NodeKind::Icon(ref icon) => {
            let color = style.text_color.modulate_alpha(opacity);
            if color.a > 0.0
                && let Some(content) = tree.content_bounds(id)
                && content.width > 0.0
                && content.height > 0.0
            {
                out.push_icon(icon, content, color);
            }
            return;
        }
        NodeKind::Sprite {
            texture,
            uv,
            nine_slice,
        } => DrawCmd::Sprite {
            bounds,
            texture,
            uv,
            tint: tint(),
            corners: style.corners,
            nine_slice,
        },
        NodeKind::Viewport { texture, uv, .. } => DrawCmd::ExternalTexture {
            bounds: tree.viewport_content_rect(id).unwrap_or(bounds),
            texture,
            uv,
            tint: tint(),
            corners: style.corners,
        },
        NodeKind::Custom {
            material,
            vertex_count,
        } => {
            let params = tree.material_parameters.get(id);
            DrawCmd::CustomMaterial {
                bounds,
                material,
                uniform_bytes: params.map_or([0; 64], |p| p.bytes),
                uniform_len: params.map_or(0, |p| p.len),
                opacity,
                vertex_count,
            }
        }
    };
    out.push(command);
}
