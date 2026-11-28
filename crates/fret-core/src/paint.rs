//! Extracts surface-local paint commands from retained nodes and cached text layout.

use fret_render::{DrawCmd, DrawList, NineSliceInsets, Rect, UvRect};
use slotmap::Key;

use crate::layout::Display;
use crate::text::{TextDirection, TextLayoutCache, TextStyle, resolve_text_style};
use crate::{NodeId, NodeKind, NodeStyle, UiTree};

#[derive(Debug)]
struct Visit {
    id: NodeId,
    z: i32,
    sibling: u32,
}

#[derive(Debug, Default)]
pub(crate) struct PaintScratch {
    root: Option<NodeId>,
    stack: Vec<Visit>,
    order: Vec<PaintStep>,
}

#[derive(Debug, Clone, Copy)]
enum PaintStep {
    Node { id: NodeId, clip_children: bool },
    PopClip,
}

impl PaintScratch {
    pub fn invalidate_order(&mut self) {
        self.root = None;
    }

    fn order(&mut self, tree: &UiTree, root: NodeId) -> &[PaintStep] {
        if self.root == Some(root) {
            return &self.order;
        }

        self.stack.clear();
        self.order.clear();
        self.stack.push(Visit {
            id: root,
            z: 0,
            sibling: 0,
        });
        while let Some(Visit { id, .. }) = self.stack.pop() {
            // SlotMap never assigns the null key to a node.
            if id.is_null() {
                self.order.push(PaintStep::PopClip);
                continue;
            }
            let style = &tree.styles[id];
            if style.display == Display::None {
                continue;
            }
            let children = tree.children(id);
            let clip_children = style.clip_children && !children.is_empty();
            self.order.push(PaintStep::Node { id, clip_children });
            if clip_children {
                self.stack.push(Visit {
                    id: NodeId::null(),
                    z: 0,
                    sibling: 0,
                });
            }
            let start = self.stack.len();
            let mut previous_z = i32::MAX;
            let mut sorted = true;
            for (sibling, &id) in children.iter().enumerate().rev() {
                let z = tree.styles[id].z_index;
                sorted &= z <= previous_z;
                previous_z = z;
                self.stack.push(Visit {
                    id,
                    z,
                    sibling: sibling as u32,
                });
            }
            if !sorted {
                self.stack[start..]
                    .sort_unstable_by_key(|visit| std::cmp::Reverse((visit.z, visit.sibling)));
            }
        }
        self.root = Some(root);
        &self.order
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
        return;
    }

    let mut scratch = tree
        .paint_scratch
        .lock()
        .expect("paint scratch lock poisoned");
    let default_text = TextStyle::default();
    for &step in scratch.order(tree, root) {
        match step {
            PaintStep::PopClip => out.push(DrawCmd::PopClip),
            PaintStep::Node { id, clip_children } => {
                let bounds = tree.bounds[id];
                if bounds.width > 0.0 && bounds.height > 0.0 {
                    paint_node(
                        tree,
                        id,
                        &tree.styles[id],
                        bounds,
                        (text_cache, &default_text, scale_factor),
                        out,
                    );
                }
                if clip_children {
                    out.push(DrawCmd::PushClip(bounds));
                }
            }
        }
    }
}

#[inline]
fn paint_node(
    tree: &UiTree,
    id: NodeId,
    style: &NodeStyle,
    bounds: Rect,
    (text_cache, default_text, scale_factor): (&mut TextLayoutCache, &TextStyle, f32),
    out: &mut DrawList,
) {
    let opacity = style.opacity.clamp(0.0, 1.0);
    if opacity == 0.0 {
        return;
    }
    let border_width = style
        .paint_border
        .unwrap_or(NineSliceInsets::all(style.border_width));
    if style.background.a > 0.0 || style.border_color.a > 0.0 || style.shadow_blur != 0.0 {
        out.push(DrawCmd::SdfQuad {
            bounds,
            fill: style.background.modulate_alpha(opacity),
            border_color: style.border_color.modulate_alpha(opacity),
            border_width,
            corners: style.corners,
            shadow_blur: style.shadow_blur,
        });
    }
    match &tree.kinds[id] {
        NodeKind::Box => {}
        NodeKind::Text(text) if !text.is_empty() && style.text_color.a > 0.0 => {
            let inset = tree.layout.text_insets(id);
            let width = Some((bounds.width - inset.left - inset.right).max(0.0));
            let text_style = tree.text_style(id).unwrap_or(default_text);
            let direction = if text_style.direction == TextDirection::Inherit {
                tree.layout.direction(id)
            } else {
                tree.root_direction
            };
            let text_style = resolve_text_style(text_style, direction, tree.root_locale.as_ref());
            let glyphs = text_cache.shape_glyph_runs(id, text, &text_style, width, scale_factor);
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
            bounds,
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
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::{Blob, GenericFamily};
    use font_test_data::AHEM;
    use fret_render::{Color, MaterialId, TextureId};
    use std::sync::Arc;

    #[test]
    fn paints_visible_siblings_in_z_order_with_balanced_child_clips() {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                clip_children: true,
                ..Default::default()
            },
        );
        let all = Rect::new(0.0, 0.0, 80.0, 60.0);
        tree.set_bounds(root, all);
        let nine_slice = NineSliceInsets::all(3.0);
        let sprite = tree.spawn(
            NodeKind::Sprite {
                texture: TextureId(1),
                uv: UvRect::FULL,
                nine_slice: Some(nine_slice),
            },
            NodeStyle {
                z_index: 1,
                opacity: 0.5,
                ..Default::default()
            },
        );
        let viewport = tree.spawn(
            NodeKind::Viewport {
                texture: TextureId(2),
                interactive: true,
            },
            NodeStyle::default(),
        );
        let custom = tree.spawn(
            NodeKind::Custom {
                material: MaterialId(3),
            },
            NodeStyle::default(),
        );
        tree.set_material_parameters(custom, &[1, 2, 3]).unwrap();
        let hidden = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                display: Display::None,
                ..Default::default()
            },
        );
        let hidden_child = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                background: Color::WHITE,
                ..Default::default()
            },
        );
        tree.append_child(hidden, hidden_child).unwrap();
        tree.set_bounds(hidden_child, all);
        for node in [sprite, viewport, hidden, custom] {
            tree.append_child(root, node).unwrap();
            tree.set_bounds(node, all);
        }
        let mut cache = TextLayoutCache::new();
        let mut list = DrawList::new();
        extract_draw_list(&tree, root, &mut cache, 1.0, &mut list);
        assert!(list.is_balanced());
        assert!(matches!(list.commands.as_slice(), [
            DrawCmd::PushClip(bounds),
            DrawCmd::ExternalTexture { texture: TextureId(2), .. },
            DrawCmd::CustomMaterial { material: MaterialId(3), uniform_len: 3, uniform_bytes, .. },
            DrawCmd::Sprite { nine_slice: Some(slices), tint, .. },
            DrawCmd::PopClip
        ] if *bounds == all && *slices == nine_slice && tint.a == 0.5 && uniform_bytes[..3] == [1, 2, 3]));
        assert_eq!(tree.hit_test(root, 10.0, 10.0), Some(sprite));

        tree.style_mut(sprite).unwrap().z_index = -1;
        tree.style_mut(root).unwrap().clip_children = false;
        assert!(tree.remove_subtree(viewport));
        extract_draw_list(&tree, root, &mut cache, 1.0, &mut list);
        assert!(matches!(
            list.commands.as_slice(),
            [DrawCmd::Sprite { .. }, DrawCmd::CustomMaterial { .. }]
        ));
        assert_eq!(tree.hit_test(root, 10.0, 10.0), Some(custom));
    }

    #[test]
    fn translates_cached_glyph_origins_after_a_local_bounds_change() {
        let mut tree = UiTree::new();
        let text = tree.spawn(
            NodeKind::Text("A".into()),
            NodeStyle {
                background: Color::WHITE,
                ..Default::default()
            },
        );
        tree.set_bounds(text, Rect::new(10.0, 15.0, 50.0, 24.0));
        let mut cache = TextLayoutCache::new();
        let fonts = cache.font_collection_mut();
        let families = fonts.register_fonts(Blob::new(Arc::new(AHEM)), None);
        fonts.set_generic_families(
            GenericFamily::SansSerif,
            families.into_iter().map(|(id, _)| id),
        );
        let mut list = DrawList::new();
        extract_draw_list(&tree, text, &mut cache, 1.0, &mut list);
        assert!(matches!(
            list.commands.as_slice(),
            [
                DrawCmd::SdfQuad { .. },
                DrawCmd::GlyphRun { glyph_count: 1, .. }
            ]
        ));
        let glyph = list.glyphs[0];
        assert_eq!(glyph.x, 10.0);
        assert!(glyph.y > 15.0);
        let capacities = (list.commands.capacity(), list.glyphs.capacity());
        tree.set_bounds(text, Rect::new(25.0, 22.0, 50.0, 24.0));
        extract_draw_list(&tree, text, &mut cache, 1.0, &mut list);
        assert_eq!(list.glyphs[0].key, glyph.key);
        assert_eq!(list.glyphs[0].x, glyph.x + 15.0);
        assert_eq!(list.glyphs[0].y, glyph.y + 7.0);
        assert_eq!(
            (list.commands.capacity(), list.glyphs.capacity()),
            capacities
        );
    }
}
