use std::hash::{Hash, Hasher};

use fret_render::{
    ClipShape, Color, Corners, DrawCmd, DrawList, GradientView, Icon, MAX_BOX_SHADOWS,
    MAX_GRADIENT_STOPS, NineSliceInsets, QuadDecorationView, Rect, UvRect,
};
use smallvec::SmallVec;

use super::MAX_NODES;
use crate::{
    NodeId, NodeKind, UiTree,
    paint::{PaintContext, PaintNode, PaintStyle, mirror_rtl, verify::Transcript},
    spatial::{ProjectionDomain, ProjectionSpace, TransformSpace},
    text::{FontStyle, LineHeight, ResolvedTextStyle, TextContent, TextDirection},
};

#[derive(Debug, Default)]
pub(in crate::paint) struct Probe {
    pub(super) layout: Transcript,
    paint: Transcript,
    icons: Vec<Icon>,
}

pub(in crate::paint) struct ProbeContext<'a> {
    pub(in crate::paint) parent: PaintContext,
    pub(in crate::paint) transforms: bool,
    pub(in crate::paint) root_font_size: f32,
    pub(in crate::paint) list: &'a DrawList,
}

impl Probe {
    /// Samples only the candidate, using exact live inputs. Dirty flags can be cleared before
    /// extraction, and independently presented roots can skip any number of intermediate frames.
    pub(in crate::paint) fn sample(
        &mut self,
        tree: &UiTree,
        nodes: &[PaintNode],
        start: usize,
        context: ProbeContext<'_>,
    ) -> Option<()> {
        self.clear();
        let parent = context.parent;
        if parent.subpixel || parent.opacity != 1.0 || parent.space.has_endpoints() {
            return None;
        }
        self.layout.option(parent.clip, Transcript::rect);
        self.layout.option(parent.layout_origin, Transcript::floats);
        self.layout.space(parent.space.world);
        context.transforms.hash(&mut self.layout);

        let mut ancestors = SmallVec::<[(usize, [f32; 2]); MAX_NODES]>::new();
        for (index, &node) in nodes.iter().enumerate() {
            let index = index + start;
            while ancestors.last().is_some_and(|&(end, _)| end == index) {
                ancestors.pop();
            }
            let origin = ancestors
                .last()
                .map(|&(_, origin)| origin)
                .or(parent.layout_origin);
            let bounds = node.rect(tree, origin)?;
            self.layout.rect(bounds);
            if node.end > index + 1 {
                ancestors.push((node.end, [bounds.x, bounds.y]));
            }
            self.node(tree, node, bounds, &context)?;
        }
        Some(())
    }

    pub(super) fn same_paint(&self, other: &Self) -> bool {
        self.paint == other.paint && self.icons == other.icons
    }

    pub(super) fn clear(&mut self) {
        self.layout.clear();
        self.paint.clear();
        self.icons.clear();
    }

    fn node(
        &mut self,
        tree: &UiTree,
        node: PaintNode,
        bounds: Rect,
        context: &ProbeContext<'_>,
    ) -> Option<()> {
        let id = node.id;
        let styles = &tree.styles;
        let flags = styles.flags[id];
        let color_matrix = tree.color_matrix(id);
        if tree.is_exiting_snapshot(id) || tree.portal_host(id).is_some() {
            return None;
        }
        let projected = tree.project_box(
            id,
            bounds,
            ProjectionSpace::new(TransformSpace::IDENTITY),
            None,
            context.transforms.then_some(ProjectionDomain::Paint),
        );
        if projected.space.has_endpoints() {
            return None;
        }
        self.layout.rect(projected.outer);
        self.layout.option(projected.local, Transcript::space);
        self.layout.floats(tree.visual_scroll_offset(id));

        let paint = &mut self.paint;
        tree.pseudo_state(id).bits().hash(paint);
        tree.node_theme_context(id).hash(paint);
        let background = tree.themed_background(id);
        background.gradient.hash(paint);
        background.image.hash(paint);
        tree.layout.direction(id).is_rtl().hash(paint);
        tree.texture_sampling(id).hash(paint);
        styles.pixel_snap(id).copied().flatten().hash(paint);
        paint.floats([flags.opacity]);
        (flags.isolation as u8).hash(paint);
        flags.blend_mode.hash(paint);
        paint.option(color_matrix, |key, matrix| {
            for row in matrix.rows {
                key.floats(row);
            }
        });
        let axes = styles.clip_axes(id);
        axes.hash(paint);
        if axes != [false; 2] || tree.text_content(id).is_some() {
            let clip = tree.padding_clip(id, projected.outer, axes);
            context
                .list
                .hash_command(&DrawCmd::PushClip(ClipShape::Box(clip)), &mut self.layout);
        }
        paint.option(styles.box_clip_path(id), |key, path| {
            key.option(path.resolve(projected.outer), |key, polygon| {
                polygon.vertices().len().hash(key);
                for &point in polygon.vertices() {
                    key.floats(point);
                }
            });
        });
        let style = PaintStyle::new(tree, id);
        paint.color(style.visual.background);
        paint.color(style.visual.border_color);
        paint.color(style.visual.tint);
        paint.floats([
            style.visual.border_width,
            style.backdrop_blur,
            tree.backdrop_saturation(id),
        ]);
        paint.floats(style.border.0);
        paint.corners(style.visual.corners);
        paint.corners(style.corners);
        let decoration = style.decoration_view();
        if let Some(view) = decoration
            && (view.shadows.len() > MAX_BOX_SHADOWS
                || view
                    .gradient
                    .is_some_and(|gradient| gradient.stops().len() > MAX_GRADIENT_STOPS))
        {
            return None;
        }
        paint.option(decoration, Transcript::decoration);
        paint.kind(tree, id, projected.outer, &mut self.layout)?;
        if let NodeKind::Icon(icon) = &tree.kinds[id] {
            self.icons.push(icon.clone());
        }

        let content = tree.text_content(id);
        content.is_some().hash(paint);
        if let Some(content) = content {
            let TextContent::Plain(text) = content else {
                return None;
            };
            let (content, style) = tree.text_layout_inputs_at(id, bounds, context.root_font_size);
            if text.len() > 512
                || tree.text_edit(id).is_some()
                || tree.text_presentation(id) != Default::default()
                || style.direction == TextDirection::Rtl
                || (style.direction != TextDirection::Ltr && !text.is_ascii())
            {
                return None;
            }
            self.layout.rect(content);
            paint.color(tree.node_foreground(id));
            (tree.text_vertical_align(id) as u8).hash(paint);
            paint.write(text.as_bytes());
            paint.text_style(style)?;
        }
        Some(())
    }
}

impl Transcript {
    fn option<T>(&mut self, value: Option<T>, write: impl FnOnce(&mut Self, T)) {
        value.is_some().hash(self);
        if let Some(value) = value {
            write(self, value);
        }
    }

    fn floats<const N: usize>(&mut self, values: [f32; N]) {
        values.map(f32::to_bits).hash(self);
    }

    fn rect(
        &mut self,
        Rect {
            x,
            y,
            width,
            height,
        }: Rect,
    ) {
        self.floats([x, y, width, height]);
    }

    fn color(&mut self, color: Color) {
        self.floats(color.to_array());
    }

    fn corners(
        &mut self,
        Corners {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        }: Corners,
    ) {
        self.floats([top_left, top_right, bottom_right, bottom_left]);
    }

    fn uv(&mut self, UvRect { u0, v0, u1, v1 }: UvRect) {
        self.floats([u0, v0, u1, v1]);
    }

    fn nine_slice(&mut self, insets: NineSliceInsets) {
        self.floats(insets.to_array());
        self.floats([insets.inset_scale]);
    }

    fn space(&mut self, space: TransformSpace) {
        std::mem::discriminant(&space).hash(self);
        for column in space.matrix() {
            self.floats(column);
        }
    }

    fn decoration(&mut self, view: QuadDecorationView<'_>) {
        let QuadDecorationView {
            ring_width,
            ring_offset,
            ring_color,
            shadows,
            gradient,
            border_style,
            border_colors,
            background_clip,
        } = view;
        self.floats([ring_width, ring_offset]);
        self.color(ring_color);
        border_style.hash(self);
        self.option(border_colors, |key, colors| {
            for color in colors.to_array() {
                key.color(color);
            }
        });
        background_clip.hash(self);
        shadows.len().hash(self);
        for shadow in shadows {
            let fret_render::BoxShadow {
                offset,
                blur,
                spread,
                color,
                inset,
            } = *shadow;
            self.floats(offset);
            self.floats([blur, spread]);
            self.color(color);
            inset.hash(self);
        }
        self.option(gradient, |key, gradient| {
            std::mem::discriminant(&gradient).hash(key);
            match gradient {
                GradientView::Linear { angle, .. } => key.floats([angle]),
                GradientView::Radial { center, radius, .. } => {
                    key.floats(center);
                    key.floats(radius);
                }
                GradientView::Conic {
                    center,
                    start_angle,
                    ..
                } => {
                    key.floats(center);
                    key.floats([start_angle]);
                }
            }
            gradient.color_space().hash(key);
            gradient.stops().len().hash(key);
            for stop in gradient.stops() {
                key.floats([stop.offset]);
                key.color(stop.color);
            }
        });
    }

    fn kind(&mut self, tree: &UiTree, id: NodeId, bounds: Rect, layout: &mut Self) -> Option<()> {
        let kind = &tree.kinds[id];
        std::mem::discriminant(kind).hash(self);
        match *kind {
            NodeKind::Box | NodeKind::Text(_) => {}
            NodeKind::RichText(_) => return None,
            NodeKind::Icon(_) => {
                self.color(tree.node_foreground(id));
                layout.option(tree.content_bounds(id), Self::rect);
                mirror_rtl(tree, id).hash(self);
            }
            NodeKind::Sprite {
                texture,
                uv,
                nine_slice,
            } => {
                let region = tree.resolved_atlas_region(id);
                if region.is_some() {
                    return None;
                }
                self.texture(tree, id, Some(texture));
                self.uv(uv);
                self.option(nine_slice, Self::nine_slice);
                mirror_rtl(tree, id).hash(self);
                tree.sprite_fit(id).hash(self);
                tree.nine_slice_style(id).hash(self);
                self.option(tree.sprite_radial_fill(id), |key, fill| {
                    key.floats([fill.amount, fill.start_angle]);
                    fill.clockwise.hash(key);
                });
            }
            NodeKind::Viewport { texture, uv, .. } => {
                self.texture(tree, id, texture);
                layout.option(
                    tree.viewport_paint_geometry(id, bounds, uv),
                    |key, (bounds, uv)| {
                        key.rect(bounds);
                        key.uv(uv);
                    },
                );
            }
            NodeKind::RenderSlot { id } => id.hash(self),
            NodeKind::Custom {
                material,
                vertex_count,
            } => {
                if tree.material_paint_leases.contains_key(id) {
                    return None;
                }
                material.hash(self);
                vertex_count.hash(self);
                if let Some(payload) = tree.material_parameters.get(id) {
                    self.write(&payload.bytes[..usize::from(payload.len)]);
                } else {
                    self.write(&[]);
                }
            }
        }
        Some(())
    }

    fn texture(&mut self, tree: &UiTree, id: NodeId, direct: Option<fret_render::TextureId>) {
        tree.texture_for_paint(id, direct).hash(self);
        self.option(
            tree.texture_resource(id)
                .and_then(|resource| resource.fallback_color),
            Self::color,
        );
    }

    fn text_style(&mut self, style: ResolvedTextStyle<'_>) -> Option<()> {
        let ResolvedTextStyle {
            font_family,
            font_size,
            font_weight,
            font_style,
            font_width,
            line_height,
            letter_spacing,
            word_spacing,
            tabular_nums,
            font_features,
            font_variations,
            text_box_trim,
            shadow,
            stroke,
            decoration,
            text_overflow,
            overflow_wrap,
            word_break,
            white_space,
            caret_color: _,
            selection_color: _,
            placeholder_color: _,
            visible_chars,
            visible_ratio,
            visible_chars_mode,
            text_effect,
            text_modifier_range,
            inline_token_paints,
            max_lines,
            wrap,
            alignment,
            direction,
            locale,
        } = style;
        if text_effect.is_some()
            || text_modifier_range.is_some()
            || !inline_token_paints.is_empty()
            || font_features.spilled()
            || font_variations.spilled()
            || font_family.len() > 128
            || locale.is_some_and(|locale| locale.len() > 128)
        {
            return None;
        }
        font_family.hash(self);
        self.floats([
            font_size,
            font_weight.value(),
            font_width,
            letter_spacing,
            word_spacing,
        ]);
        std::mem::discriminant(&font_style).hash(self);
        if let FontStyle::Oblique(angle) = font_style {
            angle.map(f32::to_bits).hash(self);
        }
        std::mem::discriminant(&line_height).hash(self);
        match line_height {
            LineHeight::MetricsRelative(height)
            | LineHeight::FontSizeRelative(height)
            | LineHeight::Absolute(height) => self.floats([height]),
        }
        tabular_nums.hash(self);
        font_features.hash(self);
        font_variations.len().hash(self);
        for &(tag, value) in font_variations {
            tag.hash(self);
            self.floats([value]);
        }
        self.option(shadow, |key, shadow| {
            key.floats(shadow.offset);
            key.color(shadow.color);
        });
        self.option(stroke, |key, stroke| {
            key.floats([stroke.width]);
            key.color(stroke.color);
        });
        decoration.line.hash(self);
        self.option(decoration.color, Self::color);
        decoration.thickness.map(f32::to_bits).hash(self);
        decoration.offset.map(f32::to_bits).hash(self);
        for value in [
            text_box_trim as u8,
            text_overflow as u8,
            overflow_wrap as u8,
            word_break as u8,
            white_space as u8,
            visible_chars_mode as u8,
            alignment as u8,
            direction as u8,
        ] {
            value.hash(self);
        }
        visible_chars.hash(self);
        visible_ratio.map(f32::to_bits).hash(self);
        max_lines.hash(self);
        wrap.hash(self);
        locale.hash(self);
        Some(())
    }
}
