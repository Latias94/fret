use fret_render::{
    BackgroundClip, BorderStyle, BorderWidths, Color, Corners, DrawList, FontResolver, FontScope,
    GlyphRunSource, GradientColorSpace, GradientView, MAX_BOX_SHADOWS, MAX_GRADIENT_STOPS,
    PositionedGlyph, QuadPaintId, Rect, TextureId, TexturePaintId, UvRect, linear_srgb_to_oklab,
    raster::{
        GlyphPlacement, GlyphRaster, GlyphRasterizer, IconRasterSize, IconRasterizer, RasterImage,
        fit_image,
    },
};

use crate::abi::{FRET_ERR_INVALID_ARGUMENT, FRET_ERR_UNSUPPORTED, FretResult};

use super::{
    atlas::{RasterKey, TILE_LIMIT, Tile},
    builder::{PacketBuilder, finite, screen_instance, unit_opacity},
    types::*,
};

#[derive(Default)]
pub(super) struct TextRaster {
    public: GlyphRasterizer,
    private: GlyphRasterizer,
    icon: IconRasterizer,
    image: RasterImage,
}

impl PacketBuilder {
    pub(super) fn quad(
        &mut self,
        list: &DrawList,
        bounds: Rect,
        fill: Color,
        border_width: BorderWidths,
        paint: Option<QuadPaintId>,
        opacity: f32,
    ) -> FretResult<()> {
        let snap = self.snap();
        let bounds = snap.map_or(bounds, |snap| snap.rect(bounds));
        let widths = snap
            .map_or(border_width, |snap| snap.border(border_width))
            .sanitized()
            .0;
        let paint = paint
            .map(|id| {
                list.quad_paint(id)
                    .copied()
                    .ok_or(FRET_ERR_INVALID_ARGUMENT)
            })
            .transpose()?
            .unwrap_or_default();
        let decoration = paint
            .decoration
            .map(|id| list.decoration(id).ok_or(FRET_ERR_INVALID_ARGUMENT))
            .transpose()?;
        let mut instance = self.local_instance(bounds, FRET_INSTANCE_QUAD)?;
        instance.color = rgba(fill)?;
        instance.radii = radii(paint.corners, bounds);
        instance.params[0] = unit_opacity(opacity);
        if bounds.width <= 0.0 || bounds.height <= 0.0 || instance.params[0] == 0.0 {
            return Ok(());
        }

        let mut outset = 0.0_f32;
        let mut ring_color = [0.0; 4];
        let mut flags = 0;
        let mut gradient = None;
        let mut shadows = &[][..];
        if let Some(decoration) = decoration {
            let [width, offset] =
                finite([decoration.ring_width, decoration.ring_offset])?.map(|v| v.max(0.0));
            if width > 0.0 && decoration.ring_color.a > 0.0 && !self.visible(bounds, 0)?.empty() {
                instance.params[1] = width;
                instance.params[2] = offset;
                ring_color = rgba(decoration.ring_color)?;
                outset = width + offset;
            }
            flags = u32::from(decoration.border_style == BorderStyle::Dashed)
                | (u32::from(decoration.background_clip == BackgroundClip::PaddingBox) << 1);
            gradient = decoration.gradient;
            shadows = &decoration.shadows[..decoration.shadows.len().min(MAX_BOX_SHADOWS)];
            for shadow in shadows {
                outset = outset.max(shadow.outer_outset());
            }
        }

        let painted = expand(bounds, [outset; 2]);
        let scissor = if instance.params[1] > 0.0 {
            self.visible_on_surface(painted, 2)?
        } else {
            self.visible(painted, 2)?
        };
        if scissor.empty() {
            return Ok(());
        }
        let pad = finite(self.aa_pad().map(|value| value + outset))?;
        instance.transform_x[3] = pad[0];
        instance.transform_y[3] = pad[1];
        if paint != Default::default() || widths != [0.0; 4] {
            let (kind, space, arguments, stops) = gradient
                .map(gradient_record)
                .transpose()?
                .unwrap_or_default();
            instance.refs[2] = self.add_aux(&[
                widths.map(f32::to_bits),
                rgba(paint.border_color)?.map(f32::to_bits),
                ring_color.map(f32::to_bits),
                arguments.map(f32::to_bits),
                [
                    flags,
                    kind,
                    (stops.len() as u32) | (space << 16),
                    shadows.len() as u32,
                ],
            ])?;
            for stop in stops {
                let [r, g, b, a] = rgba(stop.color)?;
                let rgb = match space {
                    1 => [r, g, b].map(encode_srgb),
                    2 => linear_srgb_to_oklab([r, g, b].map(f64::from)).map(|v| v as f32),
                    _ => [r, g, b],
                };
                self.add_aux(&[
                    [rgb[0] * a, rgb[1] * a, rgb[2] * a, a].map(f32::to_bits),
                    [finite([stop.offset])?[0].to_bits(), 0, 0, 0],
                ])?;
            }
            for shadow in shadows {
                let shadow = shadow.resolve(snap);
                self.add_aux(&[
                    [shadow.offset[0], shadow.offset[1], shadow.blur, 0.0].map(f32::to_bits),
                    [
                        shadow.spread[0].to_bits(),
                        shadow.spread[1].to_bits(),
                        u32::from(shadow.inset),
                        0,
                    ],
                    rgba(shadow.color)?.map(f32::to_bits),
                ])?;
            }
        }
        self.draw(
            self.target(),
            instance,
            scissor,
            builtin(FRET_CMD_DRAW, FretResourceRef::NONE),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn texture(
        &mut self,
        list: &DrawList,
        bounds: Rect,
        texture: TextureId,
        uv: UvRect,
        tint: Color,
        paint: Option<TexturePaintId>,
        sprite: bool,
    ) -> FretResult<()> {
        let bounds = self.snap().map_or(bounds, |snap| snap.rect(bounds));
        let fit = paint
            .and_then(|id| list.texture_fit(id))
            .unwrap_or_default();
        let paint = paint
            .map(|id| {
                list.texture_paint(id)
                    .copied()
                    .ok_or(FRET_ERR_INVALID_ARGUMENT)
            })
            .transpose()?
            .unwrap_or_default();
        let scissor = self.visible(bounds, 0)?;
        if scissor.empty() || unit_opacity(tint.a) == 0.0 {
            return Ok(());
        }

        let kind = if sprite {
            FRET_INSTANCE_SPRITE
        } else {
            FRET_INSTANCE_EXTERNAL_TEXTURE
        };
        let mut instance = self.local_instance(bounds, kind)?;
        instance.color = rgba(tint)?;
        instance.uv = finite([uv.u0, uv.v0, uv.u1, uv.v1])?;
        instance.radii = radii(paint.corners, bounds);
        instance.params[0] = fit as u8 as f32;
        instance.params[1] = 1.0;
        instance.params[2] = 1.0;
        if sprite {
            if let Some(insets) = paint.nine_slice.map(|insets| insets.sanitized()) {
                instance.params[1] = insets.inset_scale;
                instance.refs[2] = self.add_aux(&[insets.to_array().map(f32::to_bits)])?;
                instance.refs[3] = paint.nine_slice_style.horizontal_stretch as u32
                    | ((paint.nine_slice_style.vertical_stretch as u32) << 2)
                    | (u32::from(paint.nine_slice_style.omit_center) << 4);
            }
            if let Some(radial) = paint.radial_fill.map(|radial| radial.sanitized()) {
                instance.params[2] = radial.amount;
                instance.params[3] = radial.start_angle;
                instance.refs[3] |= u32::from(!radial.clockwise) << 5;
            }
        }
        let source = FretResourceRef {
            kind: FRET_RESOURCE_EXTERNAL_TEXTURE,
            id: texture.0,
        };
        self.draw(
            self.target(),
            instance,
            scissor,
            builtin(FRET_CMD_DRAW, source),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn glyph_run(
        &mut self,
        list: &DrawList,
        fonts: &dyn FontResolver,
        source: GlyphRunSource,
        color: Color,
        offset: [f32; 2],
        stroke_width: f32,
        tint_color_glyphs: bool,
    ) -> FretResult<()> {
        if unit_opacity(color.a) == 0.0
            || self.clip_is_empty()
            || self.transform().inverse(0.0).is_none()
        {
            return Ok(());
        }
        let offset = finite(offset)?;
        let raster =
            GlyphRaster::screen(self.scale, self.transform()).ok_or(FRET_ERR_INVALID_ARGUMENT)?;
        match source {
            GlyphRunSource::Text { start, count }
            | GlyphRunSource::PrivateText { start, count } => {
                let private = matches!(source, GlyphRunSource::PrivateText { .. });
                let end = start.checked_add(count).ok_or(FRET_ERR_INVALID_ARGUMENT)? as usize;
                let glyphs = list
                    .glyphs()
                    .get(start as usize..end)
                    .ok_or(FRET_ERR_INVALID_ARGUMENT)?;
                let modulations = list.glyph_modulations(source);
                for (index, &glyph) in glyphs.iter().enumerate() {
                    let fill = stroke_width == 0.0 && !tint_color_glyphs;
                    let color = modulations
                        .and_then(|scales| scales.get(index))
                        .map_or(color, |sample| sample.apply(color, fill));
                    if unit_opacity(color.a) == 0.0 {
                        continue;
                    }
                    let glyph = PositionedGlyph {
                        x: glyph.x + offset[0],
                        y: glyph.y + offset[1],
                        ..glyph
                    };
                    let Some(placement) = raster.placement(glyph, stroke_width) else {
                        continue;
                    };
                    let Some(tile) =
                        self.glyph_tile(list.font_scope(), fonts, placement, private)?
                    else {
                        continue;
                    };
                    self.glyph_instance(
                        placement.bounds(tile.bounds),
                        tile,
                        color,
                        tint_color_glyphs,
                    )?;
                }
            }
            GlyphRunSource::Icon { index, bounds } => {
                let icon = list
                    .icons()
                    .get(index as usize)
                    .ok_or(FRET_ERR_INVALID_ARGUMENT)?;
                let bounds = icon.fit_rect(bounds.translated(offset));
                let (bounds, density) = if let Some(snap) = self.snap() {
                    (snap.rect(bounds), snap.density())
                } else {
                    (bounds, [raster.scale * raster.zoom; 2])
                };
                let Some(size) = IconRasterSize::new(icon, bounds, density, TILE_LIMIT) else {
                    return Ok(());
                };
                let bounds = size.paint_bounds(bounds);
                if self.visible(bounds, 0)?.empty() {
                    return Ok(());
                }
                let key = RasterKey::Icon(icon.id(), size.pixels());
                let tile = if let Some(cached) = self.atlas.lookup(key) {
                    cached
                } else {
                    let tile = if self.text.icon.render(icon, size, &mut self.text.image) {
                        Some(
                            self.atlas
                                .insert(&self.text.image, Rect::default(), false)?,
                        )
                    } else {
                        None
                    };
                    self.atlas.remember(key, tile);
                    tile
                };
                if let Some(tile) = tile {
                    self.glyph_instance(bounds, tile, color, false)?;
                }
            }
        }
        Ok(())
    }

    fn glyph_tile(
        &mut self,
        scope: FontScope,
        fonts: &dyn FontResolver,
        placement: GlyphPlacement,
        private: bool,
    ) -> FretResult<Option<Tile>> {
        let key = RasterKey::Glyph(placement.variant, private);
        if let Some(cached) = self.atlas.lookup(key) {
            return Ok(cached);
        }
        let glyph = placement.variant.glyph;
        let source = fonts
            .resolve_font(glyph.font_id)
            .ok_or(FRET_ERR_INVALID_ARGUMENT)?;
        let rasterizer = if private {
            &mut self.text.private
        } else {
            &mut self.text.public
        };
        let mut scaled = rasterizer
            .scale(scope, source, placement.variant, TILE_LIMIT)
            .ok_or(FRET_ERR_INVALID_ARGUMENT)?;
        let Some(bitmap) = scaled.render_into(&mut self.text.image) else {
            self.atlas.remember(key, None);
            return Ok(None);
        };
        if self.visible(placement.bounds(bitmap.bounds), 0)?.empty() {
            return Ok(None);
        }
        let image = &mut self.text.image;
        fit_image(image, TILE_LIMIT);
        let tile = self.atlas.insert(image, bitmap.bounds, private)?;
        self.atlas.remember(key, Some(tile));
        Ok(Some(tile))
    }

    fn glyph_instance(
        &mut self,
        bounds: Rect,
        tile: Tile,
        color: Color,
        tint_color_glyphs: bool,
    ) -> FretResult<()> {
        let scissor = self.visible(bounds, 0)?;
        if scissor.empty() {
            return Ok(());
        }
        let kind = match (tile.color, tint_color_glyphs) {
            (true, true) => FRET_INSTANCE_COLOR_GLYPH_TINT,
            (true, false) => FRET_INSTANCE_COLOR_GLYPH,
            (false, _) => FRET_INSTANCE_MASK,
        };
        let mut instance = self.local_instance(bounds, kind)?;
        instance.uv = tile.uv;
        instance.color = rgba(color)?;
        let source = FretResourceRef {
            kind: FRET_RESOURCE_ATLAS,
            id: tile.page,
        };
        self.draw(
            self.target(),
            instance,
            scissor,
            builtin(FRET_CMD_DRAW, source),
        )
    }

    pub(super) fn backdrop(
        &mut self,
        bounds: Rect,
        corners: Corners,
        radius: f32,
        opacity: f32,
        saturation: f32,
    ) -> FretResult<()> {
        let opacity = unit_opacity(opacity);
        if !radius.is_finite() || radius <= 0.0 || opacity == 0.0 {
            return Ok(());
        }
        let bounds = self.snap().map_or(bounds, |snap| snap.rect(bounds));
        let scissor = self.visible(bounds, 2)?;
        if scissor.empty() {
            return Ok(());
        }
        let sigma = (0.5 * radius * self.scale).max(0.35);
        if !self.can_capture_root() || sigma > 32.0 {
            return Err(FRET_ERR_UNSUPPORTED);
        }
        let sample = scissor.padded((3.0 * sigma).ceil() as u32, self.extent);
        let capture = self.transient(FRET_FORMAT_TARGET, sample)?;
        let horizontal = self.transient(FRET_FORMAT_RGBA16_FLOAT, sample)?;
        let vertical = self.transient(FRET_FORMAT_RGBA16_FLOAT, sample)?;
        self.copy_root(sample, capture)?;
        for (target, source, axis) in [(horizontal, capture, 1.0), (vertical, horizontal, 0.0)] {
            let mut instance = screen_instance(sample.logical(self.scale), FRET_INSTANCE_BLUR)?;
            instance.params = [sigma, axis, 0.0, 0.0];
            self.draw(
                target,
                instance,
                sample,
                builtin(FRET_CMD_DRAW_REPLACE, source),
            )?;
        }

        let mut instance = self.local_instance(bounds, FRET_INSTANCE_BACKDROP)?;
        instance.radii = radii(corners, bounds);
        [instance.transform_x[3], instance.transform_y[3]] = finite(self.aa_pad())?;
        let [x, y] = sample.origin().map(|value| value as f32);
        instance.params = [x, y, finite([saturation])?[0].max(0.0), opacity];
        let mut command = builtin(FRET_CMD_DRAW_REPLACE, vertical);
        command.secondary_source = capture;
        self.draw(FretResourceRef::TARGET, instance, scissor, command)
    }
}

fn builtin(kind: u32, source: FretResourceRef) -> FretRenderCmd {
    FretRenderCmd {
        kind,
        source,
        vertex_count: 4,
        ..FretRenderCmd::default()
    }
}

fn rgba(color: Color) -> FretResult<[f32; 4]> {
    let mut rgba = color.to_array();
    rgba[3] = unit_opacity(rgba[3]);
    finite(rgba)
}

fn radii(corners: Corners, bounds: Rect) -> [f32; 4] {
    let cap = (0.5 * bounds.width.min(bounds.height)).max(0.0);
    [
        corners.top_left,
        corners.top_right,
        corners.bottom_right,
        corners.bottom_left,
    ]
    .map(|radius| {
        if radius.is_finite() {
            radius.clamp(0.0, cap)
        } else {
            0.0
        }
    })
}

fn expand(bounds: Rect, [x, y]: [f32; 2]) -> Rect {
    Rect::new(
        bounds.x - x,
        bounds.y - y,
        bounds.width + 2.0 * x,
        bounds.height + 2.0 * y,
    )
}

fn encode_srgb(color: f32) -> f32 {
    if color <= 0.003_130_8 {
        12.92 * color
    } else {
        1.055 * color.powf(1.0 / 2.4) - 0.055
    }
}

type GradientRecord<'a> = (u32, u32, [f32; 4], &'a [fret_render::GradientStop]);

fn gradient_record(gradient: GradientView<'_>) -> FretResult<GradientRecord<'_>> {
    let space = match gradient.color_space() {
        GradientColorSpace::Linear => 0,
        GradientColorSpace::Srgb => 1,
        GradientColorSpace::Oklab => 2,
    };
    let (kind, args) = match gradient {
        GradientView::Linear { angle, .. } => (1, [angle.cos(), angle.sin(), 0.0, 0.0]),
        GradientView::Radial {
            center: [x, y],
            radius: [rx, ry],
            ..
        } => (2, [x, y, rx.max(0.00001), ry.max(0.00001)]),
        GradientView::Conic {
            center: [x, y],
            start_angle,
            ..
        } => (3, [x, y, start_angle / std::f32::consts::TAU, 0.0]),
    };
    let stops = match gradient {
        GradientView::Linear { stops, .. }
        | GradientView::Radial { stops, .. }
        | GradientView::Conic { stops, .. } => stops,
    };
    Ok((
        kind,
        space,
        finite(args)?,
        &stops[..stops.len().min(MAX_GRADIENT_STOPS)],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_render::{Affine2d, FontSource, GlyphKey, font_resolver, raster::RasterContent};
    use skrifa::{FontRef, MetadataProvider};

    #[test]
    fn color_glyph_upload_preserves_the_rasterizers_premultiplied_pixels() {
        let data = font_test_data::CBDT;
        let face = FontRef::new(data).unwrap();
        let source = FontSource {
            data,
            index: 0,
            normalized_coords: &[],
            embolden: false,
            skew_degrees: None,
        };
        let glyph = PositionedGlyph {
            key: GlyphKey {
                font_id: 0,
                glyph_id: face
                    .charmap()
                    .map('😀')
                    .unwrap()
                    .to_u32()
                    .try_into()
                    .unwrap(),
                size_px_q4: 32 * 16,
            },
            x: 12.0,
            y: 50.0,
        };
        let mut list = DrawList::new();
        list.push_glyph_run(&[glyph], Color::WHITE);
        let placement = GlyphRaster::screen(1.0, Affine2d::IDENTITY)
            .unwrap()
            .placement(glyph, 0.0)
            .unwrap();
        let mut expected = RasterImage::default();
        let mut rasterizer = GlyphRasterizer::default();
        rasterizer
            .scale(list.font_scope(), source, placement.variant, TILE_LIMIT)
            .unwrap()
            .render_into(&mut expected)
            .unwrap();
        assert_eq!(expected.content, RasterContent::Color);
        assert!(
            expected
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .any(|[r, g, b, a]| { (1..255).contains(a) && (*r > 0 || *g > 0 || *b > 0) })
        );

        let mut builder = PacketBuilder::default();
        builder
            .prepare(&list, &font_resolver(|_| Some(source)), [128.0; 2], 1.0)
            .unwrap();
        assert_eq!(builder.atlas.ops.len(), 1);
        let op = builder.atlas.ops[0];
        assert_eq!(op.format, FRET_FORMAT_RGBA8_UNORM_SRGB);
        let pitch = op.row_pitch as usize;
        let start = op.staging.start as usize + pitch + 4;
        let row_bytes = expected.placement.width as usize * 4;
        for (row, pixels) in expected.data.chunks_exact(row_bytes).enumerate() {
            let offset = start + row * pitch;
            assert_eq!(&builder.atlas.staging[offset..offset + row_bytes], pixels);
        }
    }
}
