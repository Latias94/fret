//! Extracts surface-local paint commands from retained nodes and cached text layout.

use std::cmp::Reverse;

use fret_render::DrawCmd::{PopClip, PopTransform, PushClip, PushTransform};
use fret_render::{DrawCmd, DrawList, NineSliceInsets, Rect};

use crate::layout::Display;
use crate::text::TextLayoutCache;
use crate::tree::{Affine2, accessors};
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
    scopes: Vec<(usize, f32, [bool; 3])>,
}

// A node, its subtree's exclusive end, and whether its child scope clips.
type PaintNode = (NodeId, usize, Option<bool>);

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
        let overlays = tree.layer_roots().rev().filter(|&id| id != root);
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
            if style.display == Display::None {
                continue;
            }
            let start = self.order.len();
            let children_clip = (!tree.children(id).is_empty()).then(|| style.clips_children());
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
        self.root = Some(root);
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
    out.clear();
    if tree.kind(root).is_none() {
        tree.observe_frame(out);
        return;
    }
    let scratch = &tree.paint_scratch;
    let mut scratch = scratch.lock().expect("paint scratch lock poisoned");
    scratch.build_order(tree, root);
    let PaintScratch { order, scopes, .. } = &mut *scratch;
    let transformed = tree.has_visual_transforms();
    let mut parent_opacity = 1.0;
    let mut index = 0;
    loop {
        while let Some((_, opacity, pops)) = scopes.pop_if(|scope| scope.0 == index) {
            parent_opacity = opacity;
            let commands = [PopTransform, PopClip, PopTransform].into_iter().zip(pops);
            out.commands
                .extend(commands.filter_map(|(cmd, pop)| pop.then_some(cmd)));
        }
        let Some(&(id, end, children_clip)) = order.get(index) else {
            break;
        };
        index += 1;
        let style = &tree.styles[id];
        let opacity = parent_opacity * 0.0_f32.max(style.opacity).min(1.0);
        let bounds = tree.bounds[id];
        let drawable = bounds.width > 0.0 && bounds.height > 0.0;
        let clip = children_clip == Some(true);
        if opacity == 0.0 || (clip && !drawable) {
            index = end;
            continue;
        }
        let local = transformed.then(|| tree.transform(id)).flatten();
        if let Some(local) = local {
            out.push(PushTransform(local.affine(bounds).matrix()));
        }
        if drawable {
            let text = (&mut *text_cache, scale_factor);
            paint_node(tree, id, (style, bounds, opacity), text, out);
        }
        if clip {
            out.push(PushClip(bounds));
        }
        let branch = children_clip.is_some();
        let scroll = (transformed && branch)
            .then(|| tree.scroll_offset(id))
            .filter(|v| *v != [0.0; 2]);
        if let Some(offset) = scroll {
            let translation = Affine2::translation(offset.map(|v| -v));
            out.push(PushTransform(translation.matrix()));
        }
        let pops = [scroll.is_some(), clip, local.is_some()];
        if pops != [false; 3] || (branch && opacity != parent_opacity) {
            scopes.push((end, parent_opacity, pops));
            parent_opacity = opacity;
        }
    }
    drop(scratch);
    tree.observe_frame(out);
}

#[inline]
fn paint_node(
    tree: &UiTree,
    id: NodeId,
    (style, bounds, opacity): (&NodeStyle, Rect, f32),
    (text_cache, scale): (&mut TextLayoutCache, f32),
    out: &mut DrawList,
) {
    let blur = style.shadow_blur;
    let shadow = blur != 0.0 && blur.is_finite();
    if style.background.a > 0.0 || style.border_color.a > 0.0 || shadow {
        out.push(DrawCmd::SdfQuad {
            bounds,
            fill: style.background.modulate_alpha(opacity),
            border_color: style.border_color.modulate_alpha(opacity),
            border_width: style
                .paint_border
                .unwrap_or(NineSliceInsets::all(style.border_width)),
            corners: style.corners,
            shadow_blur: if shadow { blur } else { 0.0 },
            opacity,
        });
    }
    let tint = || style.tint.modulate_alpha(opacity);
    let kind = &tree.kinds[id];
    if let Some(content) = kind.text_content() {
        text_cache.paint(tree, id, content, scale, opacity, out);
        return;
    }
    let command = match *kind {
        NodeKind::Box | NodeKind::Text(_) | NodeKind::RichText(_) => return,
        NodeKind::Sprite {
            texture,
            uv,
            nine_slice,
        } => DrawCmd::Sprite {
            bounds,
            texture,
            uv,
            tint: tint(),
            nine_slice,
        },
        NodeKind::Viewport { texture, uv, .. } => DrawCmd::ExternalTexture {
            bounds: tree.viewport_content_rect(id),
            texture,
            uv,
            tint: tint(),
        },
        NodeKind::Custom { material } => {
            let params = tree.material_parameters.get(id);
            DrawCmd::CustomMaterial {
                bounds,
                material,
                uniform_bytes: params.map_or([0; 64], |p| p.bytes),
                uniform_len: params.map_or(0, |p| p.len),
                opacity,
                vertex_count: 4,
            }
        }
    };
    out.push(command);
}
