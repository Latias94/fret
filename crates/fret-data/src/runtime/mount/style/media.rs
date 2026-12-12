//! Projects texture, icon, and compositing payloads.

use fret_core::{NodeId, NodeKind, UiTree};
use fret_loader::schema::{
    BuiltinProp, FitKeyword, NineSliceAxisKeyword, SamplingKeyword, insets_record,
};
use fret_render::{AxisStretchMode, Color, TextureFit};

use super::super::{Binding, BundleError, FretBundle, paint, tree_error, vm};
use super::{
    Inputs,
    computed::PixelUnits,
    props::{enum_value, number, variant},
};

fn resolved_image(
    bundle: &FretBundle,
    input: &Inputs<'_>,
    value: vm::ValueRef<'_>,
) -> Option<fret_render::TextureId> {
    let asset = bundle.asset(value.as_asset()?)?;
    (asset.kind == 2)
        .then(|| input.mount.textures.get(&asset.digest).copied())
        .flatten()
        .filter(|texture| texture.0 != 0)
}

struct SpriteProjection {
    texture: fret_render::TextureId,
    uv: fret_render::UvRect,
    nine_slice: Option<fret_render::NineSliceInsets>,
    inset_scale: Option<f32>,
    nine_slice_style: Option<fret_render::NineSliceStyle>,
    radial_fill: Option<Option<f32>>,
    radial_start_angle: f32,
    radial_clockwise: bool,
}

impl Default for SpriteProjection {
    fn default() -> Self {
        Self {
            texture: fret_render::TextureId(0),
            uv: fret_render::UvRect::FULL,
            nine_slice: None,
            inset_scale: None,
            nine_slice_style: None,
            radial_fill: None,
            radial_start_angle: 0.0,
            radial_clockwise: true,
        }
    }
}

#[derive(Clone, Copy)]
struct BgImageProjection {
    texture: fret_render::TextureId,
    tint: fret_render::Color,
    fit: u8,
    repeat: u8,
    sampling: u8,
    slice_insets: [f32; 4],
}

#[derive(Default)]
struct TextureFallback {
    texture: Option<Option<fret_render::TextureId>>,
    color: Option<Option<fret_render::Color>>,
}

const MEDIA_NINE_SLICE_STYLE: u8 = 1 << 0;
const MEDIA_RADIAL_FILL: u8 = 1 << 1;
const MEDIA_BG_IMAGE: u8 = 1 << 2;
const MEDIA_COLOR_MATRIX: u8 = 1 << 3;
const MEDIA_BACKDROP_SATURATION: u8 = 1 << 4;
const MEDIA_FALLBACK_TEXTURE: u8 = 1 << 5;
const MEDIA_FALLBACK_COLOR: u8 = 1 << 6;
const MEDIA_INLINE_ICON: u8 = 1 << 7;

pub(super) struct MediaProjection {
    sprite: Option<SpriteProjection>,
    sprite_fit: fret_render::TextureFit,
    inline_icon: paint::InlineIcon,
    texture_fallback: TextureFallback,
    bg_image: Option<BgImageProjection>,
    viewport: Option<(NodeKind, f32)>,
    color_matrix: Option<Option<fret_render::ColorMatrix>>,
    backdrop_saturation: Option<f32>,
}

impl MediaProjection {
    pub(super) fn new(kind: &NodeKind) -> Self {
        Self {
            sprite: matches!(kind, NodeKind::Sprite { .. }).then(SpriteProjection::default),
            sprite_fit: TextureFit::Fill,
            inline_icon: paint::InlineIcon::default(),
            texture_fallback: TextureFallback::default(),
            bg_image: None,
            viewport: matches!(kind, NodeKind::Viewport { .. }).then(|| (kind.clone(), 1.0)),
            color_matrix: None,
            backdrop_saturation: None,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.sprite.is_none()
            && !self.inline_icon.has_icon()
            && self.texture_fallback.texture.is_none()
            && self.texture_fallback.color.is_none()
            && self.bg_image.is_none()
            && self.viewport.is_none()
            && self.color_matrix.is_none()
            && self.backdrop_saturation.is_none()
    }

    pub(super) fn has_background_image(&self) -> bool {
        self.bg_image.is_some()
    }

    pub(super) fn project_asset(
        &mut self,
        prop: BuiltinProp,
        value: vm::ValueRef<'_>,
        bundle: &FretBundle,
        input: &Inputs<'_>,
        tag: &str,
    ) {
        if !matches!(tag, "image" | "icon") {
            return;
        }
        let kind = if prop == BuiltinProp::Icon { 1 } else { 2 };
        let asset = value
            .as_asset()
            .and_then(|id| bundle.asset(id))
            .filter(|asset| asset.kind == kind);
        if let Some(texture) =
            asset.and_then(|asset| input.mount.textures.get(&asset.digest).copied())
        {
            self.sprite.get_or_insert_default().texture = texture;
            self.inline_icon.asset = None;
        } else {
            self.sprite = None;
            if prop == BuiltinProp::Icon {
                self.inline_icon.asset = asset
                    .and_then(|asset| input.mount.icons.get(&asset.digest))
                    .cloned();
            }
        }
    }

    pub(super) fn project_icon(
        &mut self,
        prop: BuiltinProp,
        value: vm::ValueRef<'_>,
        bundle: &FretBundle,
        tree: &vm::Scratch<'_>,
        node: NodeId,
        units: PixelUnits,
    ) {
        use BuiltinProp::*;
        match prop {
            Path => self.inline_icon.read_path(
                value
                    .as_text()
                    .and_then(|text| text.resolve(tree, bundle.text_bytes())),
                tree.tree().kind(node),
            ),
            ViewBox => {
                self.inline_icon.view_box = (|| {
                    let x = number(value.field(0)?)?;
                    let y = number(value.field(1)?)?;
                    let w = number(value.field(2)?)?;
                    let h = number(value.field(3)?)?;
                    (w > 0.0 && h > 0.0 && (x + w).is_finite() && (y + h).is_finite())
                        .then(|| fret_render::Rect::new(x, y, w, h))
                })();
            }
            StrokeWidth => {
                self.inline_icon.stroke_width = value.as_length().and_then(|v| units.pixels(v))
            }
            FillRule => self.inline_icon.even_odd = Some(variant(value, "evenodd")),
            StrokeLinecap => {
                use fret_render::StrokeLineCap as Cap;
                self.inline_icon.cap = enum_value(
                    value,
                    &[
                        ("butt", Cap::Butt),
                        ("round", Cap::Round),
                        ("square", Cap::Square),
                    ],
                );
            }
            StrokeLinejoin => {
                use fret_render::StrokeLineJoin as Join;
                self.inline_icon.join = enum_value(
                    value,
                    &[
                        ("miter", Join::Miter),
                        ("round", Join::Round),
                        ("bevel", Join::Bevel),
                    ],
                );
            }
            _ => unreachable!("only icon properties reach icon projection"),
        }
    }

    pub(super) fn project_fit(&mut self, value: vm::ValueRef<'_>) {
        let Some(fit) = value.as_u64().and_then(FitKeyword::from_hash) else {
            return;
        };
        let fit = match fit {
            FitKeyword::Contain => TextureFit::Contain,
            FitKeyword::Cover => TextureFit::Cover,
            FitKeyword::Fill | FitKeyword::Stretch => TextureFit::Fill,
            FitKeyword::ScaleDown => TextureFit::ScaleDown,
        };
        if let Some((NodeKind::Viewport { fit: current, .. }, _)) = &mut self.viewport {
            *current = fit;
        } else {
            self.sprite_fit = fit;
        }
    }

    pub(super) fn project_fallback_texture(
        &mut self,
        bundle: &FretBundle,
        input: &Inputs<'_>,
        value: vm::ValueRef<'_>,
    ) {
        self.texture_fallback.texture = Some(resolved_image(bundle, input, value));
    }

    pub(super) fn project_fallback_color(&mut self, value: vm::ValueRef<'_>) {
        self.texture_fallback.color = Some(value.as_color());
    }

    pub(super) fn project_texture(
        &mut self,
        bundle: &FretBundle,
        input: &Inputs<'_>,
        value: vm::ValueRef<'_>,
    ) {
        let texture = resolved_image(bundle, input, value);
        if let Some((
            NodeKind::Viewport {
                texture: current, ..
            },
            _,
        )) = &mut self.viewport
        {
            *current = texture;
        } else if let Some(sprite) = &mut self.sprite {
            sprite.texture = texture.unwrap_or(fret_render::TextureId(0));
        }
    }

    pub(super) fn project_uv(&mut self, value: vm::ValueRef<'_>) {
        let uv = (|| {
            Some(fret_render::UvRect {
                u0: number(value.field(0)?)?,
                v0: number(value.field(1)?)?,
                u1: number(value.field(2)?)?,
                v1: number(value.field(3)?)?,
            })
        })()
        .unwrap_or(fret_render::UvRect::FULL);
        if let Some((NodeKind::Viewport { uv: current, .. }, _)) = &mut self.viewport {
            *current = uv;
        } else if let Some(sprite) = &mut self.sprite {
            sprite.uv = uv;
        }
    }

    pub(super) fn project_interactive(&mut self, value: vm::ValueRef<'_>) {
        if let Some((NodeKind::Viewport { interactive, .. }, _)) = &mut self.viewport {
            *interactive = value.as_bool().unwrap_or_default();
        }
    }

    pub(super) fn project_stretch_shrink(&mut self, value: vm::ValueRef<'_>) {
        if let Some((_, shrink)) = &mut self.viewport {
            *shrink = number(value).unwrap_or(1.0);
        }
    }

    pub(super) fn project_nine_slice(&mut self, value: vm::ValueRef<'_>, units: PixelUnits) {
        let inset = |value: vm::ValueRef<'_>| {
            value
                .as_length()
                .and_then(|len| units.pixels(len))
                .or_else(|| number(value))
        };
        let Some(sprite) = &mut self.sprite else {
            return;
        };
        if value.is_null() == Ok(true) {
            sprite.nine_slice = None;
        } else if let Some(all) = inset(value) {
            sprite.nine_slice = Some(fret_render::NineSliceInsets::all(all));
        } else if value.len() == Some(4)
            && let (Some(left), Some(top), Some(right), Some(bottom)) = (
                value.field(0).and_then(inset),
                value.field(1).and_then(inset),
                value.field(2).and_then(inset),
                value.field(3).and_then(inset),
            )
        {
            sprite.nine_slice = Some(fret_render::NineSliceInsets {
                left,
                top,
                right,
                bottom,
                inset_scale: sprite.inset_scale.unwrap_or(1.0),
            });
        }
    }

    pub(super) fn project_inset_scale(&mut self, value: vm::ValueRef<'_>) {
        if let Some(sprite) = &mut self.sprite {
            sprite.inset_scale = number(value).filter(|n| *n > 0.0);
        }
    }

    pub(super) fn project_nine_slice_axis(
        &mut self,
        value: vm::ValueRef<'_>,
        horizontal: bool,
        bundle: &FretBundle,
        tree: &vm::Scratch<'_>,
    ) {
        let mode = value
            .as_u64()
            .and_then(NineSliceAxisKeyword::from_hash)
            .or_else(|| {
                let name = value.as_text()?.resolve(tree, bundle.text_bytes())?;
                NineSliceAxisKeyword::from_name(if name == "tile-fit" { "tile_fit" } else { name })
            });
        if let (Some(sprite), Some(mode)) = (&mut self.sprite, mode) {
            let mode = match mode {
                NineSliceAxisKeyword::Stretch => AxisStretchMode::Stretch,
                NineSliceAxisKeyword::Tile => AxisStretchMode::Tile,
                NineSliceAxisKeyword::TileFit => AxisStretchMode::TileFit,
            };
            let style = sprite.nine_slice_style.get_or_insert_default();
            if horizontal {
                style.horizontal_stretch = mode;
            } else {
                style.vertical_stretch = mode;
            }
        }
    }

    pub(super) fn project_omit_center(&mut self, value: vm::ValueRef<'_>) {
        if let (Some(sprite), Some(omit)) = (&mut self.sprite, value.as_bool()) {
            sprite.nine_slice_style.get_or_insert_default().omit_center = omit;
        }
    }

    pub(super) fn project_radial_fill(&mut self, value: vm::ValueRef<'_>) {
        if let Some(sprite) = &mut self.sprite {
            if value.is_null() == Ok(true) {
                sprite.radial_fill = Some(None);
            } else if let Some(amount) = number(value) {
                sprite.radial_fill = Some(Some(amount));
            }
        }
    }

    pub(super) fn project_radial_start(&mut self, value: vm::ValueRef<'_>) {
        if let (Some(sprite), Some(angle)) = (&mut self.sprite, number(value)) {
            sprite.radial_start_angle = angle;
        }
    }

    pub(super) fn project_radial_clockwise(&mut self, value: vm::ValueRef<'_>) {
        if let (Some(sprite), Some(clockwise)) = (&mut self.sprite, value.as_bool()) {
            sprite.radial_clockwise = clockwise;
        }
    }

    pub(super) fn project_background_image(
        &mut self,
        bundle: &FretBundle,
        binding: Binding,
        input: &Inputs<'_>,
        value: vm::ValueRef<'_>,
        units: PixelUnits,
    ) {
        if binding.pool == 4
            && let Some(desc) = bundle.bg_image_template(binding.handle)
        {
            let texture = bundle
                .asset(desc.asset_id)
                .filter(|asset| asset.kind == 2)
                .and_then(|asset| input.mount.textures.get(&asset.digest).copied());
            self.bg_image = texture.map(|texture| {
                let premultiplied = if let Some((schema, slot)) = desc.tint.as_token() {
                    input
                        .token(u16::from(schema), slot)
                        .filter(|(token, _, _)| token.tag == 0)
                        .map(|(token, _, _)| token.words.map(f32::from_bits))
                } else if desc.tint.0 & 0xC000_0000 == 0 {
                    bundle.solid_ink(desc.tint.0)
                } else {
                    None
                };
                BgImageProjection {
                    texture,
                    tint: premultiplied.map_or(Color::WHITE, straight_color),
                    fit: desc.fit,
                    repeat: desc.repeat,
                    sampling: desc.sampling,
                    slice_insets: [
                        desc.slice_top,
                        desc.slice_bottom,
                        desc.slice_start,
                        desc.slice_end,
                    ],
                }
            });
        } else if value.is_null() == Ok(true) {
            self.bg_image = None;
        } else if let Some(count) = value.len() {
            let mut texture = None;
            let mut tint = Color::WHITE;
            let mut fit = 0;
            let mut repeat = 0;
            let mut sampling = 0;
            let mut slice_insets = [0.0; 4];
            for field in (0..count).filter_map(|index| value.field(index)) {
                if field.as_asset().is_some() {
                    texture = resolved_image(bundle, input, field);
                } else if let Some(color) = field.as_color() {
                    tint = color;
                } else if let Some(mode) = field.as_u64().and_then(FitKeyword::from_hash) {
                    fit = match mode {
                        FitKeyword::Fill | FitKeyword::Stretch => 0,
                        FitKeyword::Contain => 1,
                        FitKeyword::Cover => 2,
                        FitKeyword::ScaleDown => 3,
                    };
                } else if let Some(mode) =
                    enum_value(field, &[("none", 0), ("x", 1), ("y", 2), ("both", 3)])
                {
                    repeat = mode;
                } else if let Some(mode) = field.as_u64().and_then(SamplingKeyword::from_hash) {
                    sampling = u8::from(mode == SamplingKeyword::Nearest);
                } else if field.len() == Some(4) {
                    let edge = |index| {
                        field
                            .field(index)
                            .and_then(|v| {
                                v.as_length()
                                    .and_then(|length| units.pixels(length))
                                    .or_else(|| number(v))
                            })
                            .unwrap_or(0.0)
                            .max(0.0)
                    };
                    slice_insets = [
                        insets_record::TOP,
                        insets_record::BOTTOM,
                        insets_record::START,
                        insets_record::END,
                    ]
                    .map(edge);
                }
            }
            self.bg_image = texture.map(|texture| BgImageProjection {
                texture,
                tint,
                fit,
                repeat,
                sampling,
                slice_insets,
            });
        }
    }

    pub(super) fn project_color_matrix(
        &mut self,
        bundle: &FretBundle,
        value: vm::ValueRef<'_>,
        tree: &vm::Scratch<'_>,
    ) {
        if value.is_null() == Ok(true) {
            self.color_matrix = Some(None);
        } else if let Some(text) = value
            .as_text()
            .and_then(|text| text.resolve(tree, bundle.text_bytes()))
            && let Some(matrix) = crate::patch::parse_color_matrix(text)
        {
            self.color_matrix = Some(matrix);
        }
    }

    pub(super) fn project_backdrop_saturation(&mut self, value: vm::ValueRef<'_>) {
        if value.is_null() == Ok(true) {
            self.backdrop_saturation = Some(1.0);
        } else if let Some(sat) = number(value).filter(|&n| n >= 0.0) {
            self.backdrop_saturation = Some(sat);
        }
    }

    pub(super) fn publish(
        self,
        tree: &mut UiTree,
        id: NodeId,
        previous_mask: u8,
    ) -> Result<u8, BundleError> {
        let Self {
            sprite,
            sprite_fit,
            inline_icon,
            texture_fallback,
            bg_image,
            viewport,
            color_matrix,
            backdrop_saturation,
        } = self;
        use slotmap::Key as _;

        if let Some((kind, shrink)) = viewport {
            if tree.kind(id) != Some(&kind) {
                tree.node_mut(id)
                    .map_err(tree_error)?
                    .set_kind(kind)
                    .map_err(tree_error)?;
            }
            tree.set_viewport_stretch_shrink(id, shrink)
                .map_err(tree_error)?;
        }
        let mut mask = 0u8;
        if inline_icon.has_icon() {
            inline_icon.publish(tree, id)?;
            mask |= MEDIA_INLINE_ICON;
        } else if let Some(sprite) = sprite {
            let mut nine_slice = sprite.nine_slice;
            if let Some(scale) = sprite.inset_scale {
                nine_slice.get_or_insert_default().inset_scale = scale;
            }
            let kind = NodeKind::Sprite {
                texture: sprite.texture,
                uv: sprite.uv,
                nine_slice,
            };
            if tree.kind(id) != Some(&kind) {
                tree.node_mut(id)
                    .map_err(tree_error)?
                    .set_kind(kind)
                    .map_err(tree_error)?;
            }
            let _ = tree.set_sprite_fit(id, sprite_fit);
            if let Some(style) = sprite.nine_slice_style {
                mask |= MEDIA_NINE_SLICE_STYLE;
                if tree.nine_slice_style(id) != style {
                    tree.set_nine_slice_style(id, style).map_err(tree_error)?;
                }
            } else if previous_mask & MEDIA_NINE_SLICE_STYLE != 0 {
                let default = fret_render::NineSliceStyle::default();
                if tree.nine_slice_style(id) != default {
                    tree.set_nine_slice_style(id, default).map_err(tree_error)?;
                }
            }
            if let Some(amount) = sprite.radial_fill {
                mask |= MEDIA_RADIAL_FILL;
                let fill = amount
                    .filter(|amount| amount.is_finite() && *amount < 1.0)
                    .map(|amount| {
                        fret_render::SpriteRadialFill {
                            amount,
                            start_angle: sprite.radial_start_angle,
                            clockwise: sprite.radial_clockwise,
                        }
                        .sanitized()
                    });
                if tree.sprite_radial_fill(id) != fill {
                    tree.set_sprite_radial_fill(id, fill).map_err(tree_error)?;
                }
            } else if previous_mask & MEDIA_RADIAL_FILL != 0
                && tree.sprite_radial_fill(id).is_some()
            {
                tree.set_sprite_radial_fill(id, None).map_err(tree_error)?;
            }
        } else if previous_mask & MEDIA_INLINE_ICON != 0
            || matches!(tree.kind(id), Some(NodeKind::Sprite { .. }))
        {
            tree.node_mut(id)
                .map_err(tree_error)?
                .set_kind(NodeKind::Box)
                .map_err(tree_error)?;
        }
        mask |= texture_fallback.publish(tree, id, previous_mask)?;
        if let Some(bg) = bg_image {
            mask |= MEDIA_BG_IMAGE;
            let slot = (id.data().as_ffi() as u32) & 0x3fff_ffff;
            let template_id = fret_render::PaintTemplateId(0x8000_0000 | slot);
            let ink_ref = fret_render::PaintInkRef(slot);
            tree.set_themed_paint_ink(None, ink_ref, bg.tint);
            tree.set_bg_image_template(
                template_id,
                fret_render::BgImageRomTemplate {
                    asset_id: bg.texture.0,
                    tint: ink_ref,
                    fit: bg.fit,
                    repeat: bg.repeat,
                    sampling: bg.sampling,
                    flags: 0,
                    slice_insets: bg.slice_insets,
                },
            );
            let themed = fret_core::ThemedBackground {
                image: Some(template_id),
                ..Default::default()
            };
            tree.set_node_themed_background(id, themed);
        } else if previous_mask & MEDIA_BG_IMAGE != 0 {
            tree.set_node_themed_background(id, fret_core::ThemedBackground::default());
        }
        if let Some(matrix) = color_matrix {
            mask |= MEDIA_COLOR_MATRIX;
            if tree.color_matrix(id) != matrix.as_ref() {
                tree.set_color_matrix(id, matrix).map_err(tree_error)?;
            }
        } else if previous_mask & MEDIA_COLOR_MATRIX != 0 && tree.color_matrix(id).is_some() {
            tree.set_color_matrix(id, None).map_err(tree_error)?;
        }
        if let Some(saturation) = backdrop_saturation {
            mask |= MEDIA_BACKDROP_SATURATION;
            if tree.backdrop_saturation(id) != saturation {
                tree.set_backdrop_saturation(id, saturation)
                    .map_err(tree_error)?;
            }
        } else if previous_mask & MEDIA_BACKDROP_SATURATION != 0
            && tree.backdrop_saturation(id) != 1.0
        {
            tree.set_backdrop_saturation(id, 1.0).map_err(tree_error)?;
        }
        Ok(mask)
    }
}

impl TextureFallback {
    pub(super) fn publish(
        self,
        tree: &mut UiTree,
        id: NodeId,
        previous_mask: u8,
    ) -> Result<u8, BundleError> {
        let mut mask = 0;
        if self.texture.is_some() {
            mask |= MEDIA_FALLBACK_TEXTURE;
        }
        if self.color.is_some() {
            mask |= MEDIA_FALLBACK_COLOR;
        }
        let apply = (mask | previous_mask) & (MEDIA_FALLBACK_TEXTURE | MEDIA_FALLBACK_COLOR);
        if apply != 0 {
            let mut resource = tree.texture_resource(id).copied().unwrap_or_default();
            if apply & MEDIA_FALLBACK_TEXTURE != 0 {
                resource.fallback_texture = self.texture.flatten();
            }
            if apply & MEDIA_FALLBACK_COLOR != 0 {
                resource.fallback_color = self.color.flatten();
            }
            tree.set_texture_resource(id, resource)
                .map_err(tree_error)?;
        }
        Ok(mask)
    }
}

fn straight_color([r, g, b, a]: [f32; 4]) -> Color {
    if a > 0.0 {
        Color::from_linear(r / a, g / a, b / a, a)
    } else {
        Color::TRANSPARENT
    }
}
