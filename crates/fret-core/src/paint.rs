//! Extracts surface-local paint commands from retained nodes and cached text layout.

use fret_render::{DrawCmd, DrawList, NineSliceInsets, Rect, UvRect};

use crate::layout::Display;
use crate::text::{TextLayoutCache, TextStyle};
use crate::tree::Affine2;
use crate::{NodeId, NodeKind, NodeStyle, UiTree};

#[derive(Debug)]
enum Visit {
    Node {
        id: NodeId,
        z: i32,
        sibling: usize,
    },
    Exit {
        id: NodeId,
        start: usize,
        clip: bool,
    },
}

#[derive(Debug, Default)]
pub(crate) struct PaintScratch {
    root: Option<NodeId>,
    stack: Vec<Visit>,
    order: Vec<PaintStep>,
    scopes: Vec<(f32, bool, bool)>,
}

#[derive(Debug, Clone, Copy)]
enum PaintStep {
    Node {
        id: NodeId,
        after_subtree: usize,
        clip: bool,
    },
    PopScope {
        clip: bool,
    },
}

impl PaintScratch {
    pub fn invalidate_order(&mut self) {
        self.root = None;
    }

    fn build_order(&mut self, tree: &UiTree, root: NodeId) {
        if self.root == Some(root) {
            return;
        }

        self.stack.clear();
        self.order.clear();
        for layer in tree
            .layers()
            .paint_order()
            .rev()
            .filter(|layer| layer.root != root)
        {
            self.stack.push(Visit::Node {
                id: layer.root,
                z: 0,
                sibling: 0,
            });
        }
        self.stack.push(Visit::Node {
            id: root,
            z: 0,
            sibling: 0,
        });
        while let Some(visit) = self.stack.pop() {
            let id = match visit {
                Visit::Node { id, .. } => id,
                Visit::Exit { id, start, clip } => {
                    self.order.push(PaintStep::PopScope { clip });
                    self.order[start] = PaintStep::Node {
                        id,
                        after_subtree: self.order.len(),
                        clip,
                    };
                    continue;
                }
            };
            let style = &tree.styles[id];
            if style.display == Display::None {
                continue;
            }
            let children = tree.children(id);
            let start = self.order.len();
            let clip = style.clips_children() && !children.is_empty();
            self.order.push(PaintStep::Node {
                id,
                after_subtree: start + 1,
                clip,
            });
            if !children.is_empty() {
                self.stack.push(Visit::Exit { id, start, clip });
            }
            let start = self.stack.len();
            let mut previous_z = i32::MAX;
            let mut sorted = true;
            for (sibling, &id) in children.iter().enumerate().rev() {
                if tree.layers().is_layer_root(id) {
                    continue;
                }
                let z = tree.styles[id].z_index;
                sorted &= z <= previous_z;
                previous_z = z;
                self.stack.push(Visit::Node { id, z, sibling });
            }
            if !sorted {
                self.stack[start..].sort_unstable_by_key(|visit| match *visit {
                    Visit::Node { z, sibling, .. } => std::cmp::Reverse((z, sibling)),
                    Visit::Exit { .. } => unreachable!("sorting only siblings"),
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

    let mut scratch = tree
        .paint_scratch
        .lock()
        .expect("paint scratch lock poisoned");
    scratch.build_order(tree, root);
    let PaintScratch { order, scopes, .. } = &mut *scratch;
    scopes.clear();
    let transformed = tree.has_visual_transforms();
    let default_text = TextStyle::default();
    let mut parent_opacity = 1.0;
    let mut index = 0;
    while let Some(&step) = order.get(index) {
        index += 1;
        match step {
            PaintStep::PopScope { clip } => {
                let (opacity, local, scroll) = scopes.pop().expect("balanced paint scope");
                parent_opacity = opacity;
                if scroll {
                    out.push(DrawCmd::PopTransform);
                }
                if clip {
                    out.push(DrawCmd::PopClip);
                }
                if local {
                    out.push(DrawCmd::PopTransform);
                }
            }
            PaintStep::Node {
                id,
                after_subtree,
                clip,
            } => {
                let style = &tree.styles[id];
                let opacity = parent_opacity * 0.0_f32.max(style.opacity).min(1.0);
                let bounds = tree.bounds[id];
                let drawable = bounds.width > 0.0 && bounds.height > 0.0;
                if opacity == 0.0 || (clip && !drawable) {
                    index = after_subtree;
                    continue;
                }
                let local = transformed.then(|| tree.transform(id)).flatten();
                if let Some(local) = local {
                    out.push(DrawCmd::PushTransform(local.affine(bounds).matrix()));
                }
                if drawable {
                    paint_node(
                        tree,
                        id,
                        style,
                        bounds,
                        opacity,
                        (text_cache, &default_text, scale_factor),
                        out,
                    );
                }
                if index < after_subtree {
                    if clip {
                        out.push(DrawCmd::PushClip(bounds));
                    }
                    let offset = if transformed {
                        tree.scroll_offset(id)
                    } else {
                        [0.0; 2]
                    };
                    let scroll = offset != [0.0; 2];
                    if scroll {
                        out.push(DrawCmd::PushTransform(
                            Affine2::translation(offset.map(|v| -v)).matrix(),
                        ));
                    }
                    scopes.push((parent_opacity, local.is_some(), scroll));
                    parent_opacity = opacity;
                } else if local.is_some() {
                    out.push(DrawCmd::PopTransform);
                }
            }
        }
    }
    drop(scratch);
    tree.observe_frame(out);
}

#[inline]
fn paint_node(
    tree: &UiTree,
    id: NodeId,
    style: &NodeStyle,
    bounds: Rect,
    opacity: f32,
    (text_cache, default_text, scale_factor): (&mut TextLayoutCache, &TextStyle, f32),
    out: &mut DrawList,
) {
    let border_width = style
        .paint_border
        .unwrap_or(NineSliceInsets::all(style.border_width));
    let shadow = style.shadow_blur.is_finite() && style.shadow_blur != 0.0;
    if style.background.a > 0.0 || style.border_color.a > 0.0 || shadow {
        out.push(DrawCmd::SdfQuad {
            bounds,
            fill: style.background.modulate_alpha(opacity),
            border_color: style.border_color.modulate_alpha(opacity),
            border_width,
            corners: style.corners,
            shadow_blur: if shadow { style.shadow_blur } else { 0.0 },
            opacity,
        });
    }
    match &tree.kinds[id] {
        NodeKind::Box => {}
        NodeKind::Text(text) if !text.is_empty() && style.text_color.a > 0.0 => {
            let inset = tree.layout.text_insets(id);
            let width = Some((bounds.width - inset.left - inset.right).max(0.0));
            let text_style = tree.text_style(id).unwrap_or(default_text).resolve(
                tree.layout.direction(id),
                tree.root_locale.as_ref(),
                tree.layout.root_font_size(),
            );
            let glyphs = text_cache.shape_glyph_runs(id, text, text_style, width, scale_factor);
            if !glyphs.is_empty() {
                out.push_glyph_run_at(
                    glyphs,
                    style.text_color.modulate_alpha(opacity),
                    (bounds.x + inset.left, bounds.y + inset.top),
                );
            }
        }
        NodeKind::Text(_) => {}
        NodeKind::Sprite {
            texture,
            uv,
            nine_slice,
        } => out.push(DrawCmd::Sprite {
            bounds,
            texture: *texture,
            uv: *uv,
            tint: style.tint.modulate_alpha(opacity),
            nine_slice: *nine_slice,
        }),
        NodeKind::Viewport { texture, .. } => out.push(DrawCmd::ExternalTexture {
            bounds: tree.viewport_content_rect(id),
            texture: *texture,
            uv: UvRect::FULL,
            tint: style.tint.modulate_alpha(opacity),
        }),
        NodeKind::Custom { material } => {
            let parameters = tree.material_parameters.get(id);
            out.push(DrawCmd::CustomMaterial {
                bounds,
                material: *material,
                uniform_bytes: parameters.map_or([0; 64], |p| p.bytes),
                uniform_len: parameters.map_or(0, |p| p.len),
                opacity,
                vertex_count: 4,
            });
        }
    }
}
