//! Extract drawable instances, bounds, and batching barriers from a draw list.

use std::sync::PoisonError;

use fret_render::{
    Color, DrawCmd, DrawList, FontSource, GlyphRunSource, GradientPayloadIndex, Icon,
    PositionedGlyph, QuadPaintId, Rect, TextureId, UvRect,
};

use super::instances::{
    GlyphInstance, ImageInstance, MaterialInstance, QuadInstance, unit_opacity,
};
use super::snap::{
    glyph_distance, glyph_raster, icon_raster_bounds, material_scissor, screen_snap,
    visible_projected_bounds,
};
use super::{
    BackdropDraw, BatchKey, Bounds, ClipState, FrameStats, Geometry, GpuAdmissionResource,
    IDENTITY, LayerState, Matrix, Pipeline, PreparedPass, PreparedTexture, RenderError,
    RenderSlotEntry, ResourceRevisions, WgpuUiRenderer, affine_xy, mul, quad_style,
    transformed_bounds,
};

pub(super) type GlyphCollection<'a> = (
    &'a mut Vec<GlyphPagePin>,
    Option<&'a mut super::admission::SandboxPass>,
    &'a mut GlyphInkCache,
);
use crate::TextureSamplerDesc;
use crate::atlas::{GlyphAtlas, GlyphAtlasBudget, GlyphInkCache, GlyphPagePin};

pub(super) fn quad_pipeline(effects: [f32; 4], gradient: Option<GradientPayloadIndex>) -> Pipeline {
    if gradient.is_some() {
        return Pipeline::GradientQuad;
    }
    // Use the flag from the same packing routine that sets it on plain quads.
    let simple = quad_style::plain_quad_style(1.0)[1].to_bits();
    if effects[1].to_bits() & simple != 0 {
        Pipeline::SimpleQuad
    } else {
        Pipeline::Quad
    }
}

pub(super) fn quad_gradient(
    list: &DrawList,
    paint: Option<QuadPaintId>,
) -> Result<Option<GradientPayloadIndex>, RenderError> {
    let gradient = paint.and_then(|id| list.quad_gradient(id));
    if let Some(index) = gradient
        && list
            .paint_payloads()
            .and_then(|rows| rows.gradient(index))
            .is_none()
    {
        return Err(RenderError::InvalidDrawPayload);
    }
    Ok(gradient)
}

fn opaque_quad_cover(
    key: BatchKey,
    fill: Color,
    opacity: f32,
    clip: ClipState,
    depthless: bool,
) -> bool {
    key.pipeline == Pipeline::SimpleQuad
        && depthless
        && clip.chain == 0
        && fill.a == 1.0
        && opacity == 1.0
        && [fill.r, fill.g, fill.b].into_iter().all(f32::is_finite)
}

fn non_planar_transform(matrix: Matrix) -> bool {
    // A shared camera projection cannot make disjoint regions of the z=0 plane overlap.
    [matrix[0][2], matrix[1][2], matrix[3][2]] != [0.0; 3]
}

enum GlyphSource<'a> {
    Text(&'a [PositionedGlyph], bool),
    Icon(&'a Icon, Rect),
}

fn resolve_glyph_run(
    list: &DrawList,
    source: GlyphRunSource,
) -> Result<GlyphSource<'_>, RenderError> {
    match source {
        GlyphRunSource::Text { start, count } | GlyphRunSource::PrivateText { start, count } => {
            let private = matches!(source, GlyphRunSource::PrivateText { .. });
            let start = start as usize;
            let end = start
                .checked_add(count as usize)
                .ok_or(RenderError::InvalidGlyphRange)?;
            list.glyphs()
                .get(start..end)
                .map(|glyphs| GlyphSource::Text(glyphs, private))
        }
        GlyphRunSource::Icon { index, bounds } => list
            .icons()
            .get(index as usize)
            .map(|icon| GlyphSource::Icon(icon, bounds)),
    }
    .ok_or(RenderError::InvalidGlyphRange)
}

impl WgpuUiRenderer {
    pub(super) fn collect<'a>(
        &mut self,
        geometry: &mut Geometry,
        list: &DrawList,
        (pass, previous_layers): (&mut PreparedPass, Option<&LayerState>),
        revisions: &mut ResourceRevisions,
        fonts: &impl Fn(u32) -> Option<FontSource<'a>>,
        mut glyph_collection: Option<GlyphCollection<'_>>,
    ) -> Result<FrameStats, RenderError> {
        let (width, height) = pass.signature.logical_size;
        let scale = pass.signature.scale;
        let limits = pass.signature.admission;
        let mut stats = FrameStats::default();
        geometry.batcher.begin();
        geometry.instances.clear();
        geometry.gpu_clips.clear();
        geometry.clips.clear();
        geometry.clip_records.clear();
        geometry.polygon_planes.clear();
        geometry.transforms.clear();
        geometry.transforms.push(IDENTITY);
        geometry.transform_ids.clear();
        geometry.transform_stack.clear();
        geometry.layers.clear();
        geometry.backdrops.clear();
        geometry.render_slots.clear();
        geometry.sandbox_flux = pass.signature.sandbox.map(|_| 0);
        geometry.sandbox_scale = scale;
        geometry.sandbox_samples = pass.signature.target.sample_count();
        let surface_bounds = Bounds::from_rect(Rect::new(0.0, 0.0, width, height));
        geometry.world_bounds = pass.signature.world_space.then_some(surface_bounds);
        let font_scope = list.font_scope();
        let mut transform = 0;
        let surface_clip = ClipState::new(surface_bounds);
        let mut clip = surface_clip;
        let world_space = pass.signature.world_space;
        let depthless = pass.signature.target.depth_format().is_none();
        let screen_scale = (!world_space).then_some(scale);
        let scope_raster = |matrix| {
            let mut raster = glyph_raster(scale, matrix, world_space);
            raster.offset =
                std::array::from_fn(|axis| raster.offset[axis] + list.pixel_origin()[axis]);
            raster
        };
        let mut raster = scope_raster(IDENTITY);
        let mut distance = glyph_distance(IDENTITY, world_space);
        let mut snap_mode = fret_render::SnapMode::Pixel;
        let scope_snap = |matrix, mode| {
            screen_scale
                .filter(|_| mode == fret_render::SnapMode::Pixel)
                .and_then(|scale| screen_snap(scale, matrix, list.pixel_origin()))
        };
        let mut snap = scope_snap(IDENTITY, snap_mode);
        for cmd in list.commands() {
            geometry.check_sandbox_flux(pass)?;
            let hidden = geometry.layers.is_hidden();
            // Hidden scopes still validate clip and transform nesting.
            if hidden
                && !matches!(
                    cmd,
                    DrawCmd::PushLayer { .. }
                        | DrawCmd::PopLayer
                        | DrawCmd::PushClip(_)
                        | DrawCmd::PopClip
                        | DrawCmd::PushTransform(_)
                        | DrawCmd::PopTransform
                        | DrawCmd::RenderSlot { .. }
                        | DrawCmd::GlyphRun { .. }
                )
            {
                continue;
            }
            match *cmd {
                DrawCmd::SdfQuad {
                    mut bounds,
                    fill,
                    mut border_width,
                    paint,
                    opacity,
                } => {
                    if let Some(snap) = snap {
                        bounds = snap.rect(bounds);
                        border_width = snap.border(border_width);
                    }
                    let projected = transform != 0 || pass.signature.world_space;
                    if !projected && paint.is_none() && border_width == Default::default() {
                        let effects = quad_style::plain_quad_style(opacity);
                        let mut key = BatchKey::quad(Pipeline::SimpleQuad, transform);
                        key.opaque_cover =
                            opaque_quad_cover(key, fill, effects[2], clip, depthless);
                        stats.quad_instances +=
                            u32::from(geometry.push(key, bounds, clip, |_, clip| QuadInstance {
                                bounds,
                                fill: fill.to_array(),
                                effects,
                                meta: [clip, 0, 0, 0],
                            }));
                        continue;
                    }
                    let gradient = quad_gradient(list, paint)?;
                    let paint = paint
                        .map(|id| {
                            list.quad_paint(id)
                                .copied()
                                .ok_or(RenderError::InvalidDrawPayload)
                        })
                        .transpose()?
                        .unwrap_or_default();
                    let decoration = if let Some(id) = paint.decoration {
                        let mut data = list.decoration(id).ok_or(RenderError::InvalidDecoration)?;
                        if gradient.is_some() {
                            data.gradient = None;
                        }
                        let ring_visible = data.ring_width > 0.0
                            && data.ring_color.a > 0.0
                            && geometry
                                .clipped_bounds(Bounds::from_rect(bounds), clip, transform)
                                .is_some();
                        Some((data, ring_visible))
                    } else {
                        None
                    };
                    let style = quad_style::pack_quad_style(
                        paint.border_color,
                        border_width,
                        paint.corners,
                        opacity,
                        decoration,
                        snap,
                        projected,
                    );
                    let mut key = BatchKey::quad(quad_pipeline(style.effects, gradient), transform);
                    key.opaque_cover =
                        opaque_quad_cover(key, fill, style.effects[2], clip, depthless);
                    let cull_clip = if style.has_ring() { surface_clip } else { clip };
                    let matrix = geometry.transforms[transform];
                    let projective_pad = if affine_xy(matrix) { 0.0 } else { 1.5 / scale };
                    if let Some(visible) =
                        style
                            .padded_bounds(bounds, scale, &matrix)
                            .and_then(|visual| {
                                geometry.clipped_bounds_with_pad(
                                    visual,
                                    cull_clip,
                                    transform,
                                    projective_pad,
                                )
                            })
                    {
                        let ordering = projected.then(|| {
                            // The camera can widen the AA fringe. Bound the full expansion
                            // allowed by pad_projected_vertex in sdf_quad.wgsl.
                            let [pad_x, pad_y] = [bounds.width, bounds.height]
                                .map(|size| style.effects[3] + (size * 0.25).clamp(1.0, 32.0));
                            let padded = Bounds {
                                min: [bounds.x - pad_x, bounds.y - pad_y],
                                max: [
                                    bounds.x + bounds.width + pad_x,
                                    bounds.y + bounds.height + pad_y,
                                ],
                            };
                            geometry
                                .clipped_bounds(padded, cull_clip, transform)
                                .unwrap_or(cull_clip.rect)
                        });
                        geometry.push_visible(key, clip, visible, ordering, |geometry, clip| {
                            let contour = style
                                .contour
                                .as_ref()
                                .map_or(0, |record| geometry.instances.extra(record));
                            let decoration = style.decoration.as_ref().map_or(0, |record| {
                                geometry.instances.write_extra(|words| record.write(words))
                            });
                            QuadInstance {
                                bounds,
                                fill: QuadInstance::fill_word(fill, gradient),
                                effects: style.effects,
                                meta: [clip, contour, decoration, 0],
                            }
                        });
                        stats.quad_instances += 1;
                    }
                }
                DrawCmd::BackdropBlur {
                    mut bounds,
                    corners,
                    radius,
                    opacity,
                    saturation,
                } => {
                    if !world_space && radius.is_finite() && radius > 0.0 && opacity > 0.0 {
                        if let Some(snap) = snap {
                            bounds = snap.rect(bounds);
                        }
                        let clip = geometry.texture_clip(
                            clip,
                            bounds,
                            corners,
                            transform,
                            screen_scale,
                            limits.max_clip_paths,
                        )?;
                        if let Some(visible) =
                            geometry.clipped_bounds(Bounds::from_rect(bounds), clip, transform)
                        {
                            let physical_radius = f64::from(radius) * f64::from(scale);
                            GpuAdmissionResource::BlurRadius
                                .check(physical_radius.ceil() as u64, limits.max_blur_radius)?;
                            let mut draw = BackdropDraw::new(visible, radius, scale, saturation);
                            draw.scope = geometry.layers.scope();
                            let key = BatchKey::quad(
                                Pipeline::Backdrop(geometry.backdrops.len() as u32),
                                transform,
                            );
                            geometry.backdrops.push(draw);
                            geometry.layers.include_backdrop(draw.sample_bounds);
                            geometry.push_visible(key, clip, visible, None, |_, clip| {
                                ImageInstance::new(
                                    bounds,
                                    Color::WHITE.modulate_alpha(opacity.min(1.0)),
                                    UvRect::FULL,
                                    clip,
                                    1,
                                )
                            });
                        }
                    }
                }
                DrawCmd::Sprite {
                    mut bounds,
                    texture,
                    uv,
                    tint,
                    paint,
                }
                | DrawCmd::ExternalTexture {
                    mut bounds,
                    texture,
                    uv,
                    tint,
                    paint,
                } => {
                    if let Some(snap) = snap {
                        bounds = snap.rect(bounds);
                    }
                    let sprite = matches!(cmd, DrawCmd::Sprite { .. });
                    let background = if sprite {
                        paint.and_then(|id| list.texture_bg_image(id))
                    } else {
                        None
                    };
                    if let Some(background) = background
                        && list
                            .paint_payloads()
                            .and_then(|rows| rows.bg_image(background.index))
                            .is_none()
                    {
                        return Err(RenderError::InvalidDrawPayload);
                    }
                    let mut flags = self.texture_flags(texture, revisions)?;
                    if sprite
                        && background.is_none()
                        && let Some(fit) = paint.and_then(|id| list.texture_fit(id))
                    {
                        flags |= (fit as u32) << 3;
                    }
                    let paint = paint
                        .map(|id| {
                            list.texture_paint(id)
                                .copied()
                                .ok_or(RenderError::InvalidDrawPayload)
                        })
                        .transpose()?
                        .unwrap_or_default();
                    flags |=
                        u32::from(paint.sampling == fret_render::TextureSampling::Nearest) << 11;
                    let clip = geometry.texture_clip(
                        clip,
                        bounds,
                        paint.corners,
                        transform,
                        screen_scale,
                        limits.max_clip_paths,
                    )?;
                    let pipeline = if background.is_some() {
                        Pipeline::BgImage(texture.0)
                    } else if sprite {
                        Pipeline::Sprite(texture.0)
                    } else {
                        Pipeline::External(texture.0)
                    };
                    let pushed = geometry.push(
                        BatchKey::quad(pipeline, transform),
                        bounds,
                        clip,
                        |geometry, clip| {
                            let image = ImageInstance::new(bounds, tint, uv, clip, flags);
                            if let Some(background) = background {
                                image.with_bg_image(background)
                            } else if sprite {
                                image.with_sprite_paint(paint, &mut geometry.instances)
                            } else {
                                image
                            }
                        },
                    );
                    if sprite {
                        stats.sprite_instances += u32::from(pushed);
                    } else {
                        stats.external_textures += u32::from(pushed);
                    }
                }
                DrawCmd::GlyphRun {
                    source,
                    color,
                    offset,
                    stroke_width,
                    tint_color_glyphs,
                } => {
                    let raw_source = source;
                    let source = resolve_glyph_run(list, source)?;
                    if hidden
                        || clip.rect.is_empty()
                        || unit_opacity(color.a) == 0.0
                        || matches!(source, GlyphSource::Text([], _))
                    {
                        continue;
                    }
                    let Some((pins, sandbox, ink)) = glyph_collection.as_mut() else {
                        // A glyph might overhang its pen. Its visible bounds cannot
                        // exceed the current clip, regardless of the font resolver.
                        if geometry.layers.scope() != 0 {
                            geometry.emit_pending_layer_composites();
                            geometry.layers.include(clip.rect);
                        }
                        continue;
                    };
                    pass.consulted_atlas = true;
                    let private = matches!(source, GlyphSource::Text(_, true));
                    let base_color = color.to_array();
                    let clipped_bounds = |geometry: &Geometry, bounds| {
                        geometry.clipped_bounds(Bounds::from_rect(bounds), clip, transform)
                    };
                    let mut emit = |geometry: &mut Geometry,
                                    tile: Option<crate::atlas::Tile>,
                                    clipped: Option<Bounds>,
                                    glyph_color: [f32; 4]| {
                        if let (Some(tile), Some(clipped)) = (tile, clipped) {
                            use fret_render::glyph::{GlyphMaskKind, GlyphMaskMeta};
                            let mask = if tint_color_glyphs
                                && tile.mask.kind() == GlyphMaskKind::ColorBitmap
                            {
                                GlyphMaskMeta::new(GlyphMaskKind::ColorTintMask, 0, false)
                            } else {
                                tile.mask
                            };
                            let pipeline = if private {
                                Pipeline::PrivateGlyph(tile.page)
                            } else {
                                Pipeline::Glyph(tile.page)
                            };
                            geometry.push_visible(
                                BatchKey::quad(pipeline, transform),
                                clip,
                                clipped,
                                None,
                                |_, clip| GlyphInstance {
                                    bounds: tile.bounds,
                                    color: glyph_color,
                                    meta: [
                                        clip,
                                        tile.texels[0],
                                        tile.texels[1],
                                        mask.bits() | (tile.array_layer << 16),
                                    ],
                                },
                            );
                            stats.glyph_instances += 1;
                        }
                    };
                    match source {
                        GlyphSource::Text(glyphs, private) => {
                            let eviction_limit = pass
                                .signature
                                .admission
                                .glyph_evictions(pass.signature.sandbox);
                            let (public_atlas, private_atlas, restricted) =
                                if let Some(sandbox) = sandbox {
                                    (&mut sandbox.public, &mut sandbox.private, true)
                                } else {
                                    (&mut self.atlas, &mut self.private_atlas, false)
                                };
                            let atlas = if private {
                                let atlas = private_atlas
                                    .get_or_insert_with(|| {
                                        let linear = &self.samplers[&TextureSamplerDesc::LINEAR];
                                        let mut atlas = GlyphAtlas::new(
                                            &self.textures_layout,
                                            &self.sdf_layout,
                                            linear,
                                        );
                                        atlas.set_budget(GlyphAtlasBudget {
                                            max_pages: if restricted { 1 } else { 4 },
                                            max_bytes: if restricted {
                                                256 * 1024
                                            } else {
                                                4 * 1024 * 1024
                                            },
                                        });
                                        if restricted {
                                            atlas.max_new_glyphs = 16;
                                        }
                                        atlas.begin_frame();
                                        Box::new(atlas)
                                    })
                                    .as_mut();
                                atlas.max_evictions =
                                    super::prepare::private_eviction_limit(pass.signature);
                                atlas
                            } else {
                                public_atlas.max_evictions = eviction_limit;
                                public_atlas
                            };
                            let modulations = list.glyph_modulations(raw_source);
                            let modulate_fill = stroke_width == 0.0 && !tint_color_glyphs;
                            let ink = if private {
                                &mut ink.private
                            } else {
                                &mut ink.public
                            };
                            ink.note_run(glyphs.len());
                            for (index, &glyph) in glyphs.iter().enumerate() {
                                let glyph_color = modulations
                                    .and_then(|slice| slice.get(index))
                                    .map_or(color, |sample| sample.apply(color, modulate_fill));
                                if unit_opacity(glyph_color.a) == 0.0 {
                                    continue;
                                }
                                geometry.check_sandbox_flux(pass)?;
                                let glyph = fret_render::PositionedGlyph {
                                    x: glyph.x + offset[0],
                                    y: glyph.y + offset[1],
                                    ..glyph
                                };
                                let mut clipped = None;
                                let tile = atlas.tile(
                                    &self.device,
                                    (font_scope, glyph, stroke_width),
                                    (raster, distance, snap_mode),
                                    fonts,
                                    (pins, ink),
                                    |bounds| {
                                        clipped = clipped_bounds(geometry, bounds);
                                        clipped.is_some()
                                    },
                                )?;
                                emit(geometry, tile, clipped, glyph_color.to_array());
                            }
                        }
                        GlyphSource::Icon(icon, bounds) => {
                            let icon_bounds =
                                icon_raster_bounds(icon.fit_rect(bounds), snap, raster);
                            let mut clipped = None;
                            let eviction_limit = pass
                                .signature
                                .admission
                                .glyph_evictions(pass.signature.sandbox);
                            let atlas = match sandbox {
                                Some(sandbox) => &mut sandbox.public,
                                None => &mut self.atlas,
                            };
                            atlas.max_evictions = eviction_limit;
                            let tile = atlas.icon_tile(
                                &self.device,
                                icon,
                                icon_bounds,
                                pins,
                                |bounds| {
                                    clipped = clipped_bounds(geometry, bounds);
                                    clipped.is_some()
                                },
                            )?;
                            emit(geometry, tile, clipped, base_color);
                        }
                    }
                }
                DrawCmd::CustomMaterial {
                    bounds,
                    material,
                    payload,
                    opacity,
                    vertex_count,
                } => {
                    if pass.signature.sandbox.is_some() {
                        return Err(RenderError::SandboxHostDraw);
                    }
                    let target =
                        self.batch_target(pass.signature.target, geometry.layers.scope())?;
                    let registered = self
                        .materials
                        .get(&(material, target))
                        .ok_or(RenderError::MissingMaterial(material))?;
                    revisions
                        .materials
                        .insert((material, target, registered.revision));
                    let groups = registered
                        .extra_groups
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if let Some(missing) = registered
                        .extra_layouts
                        .iter()
                        .zip(groups.iter())
                        .position(|(layout, group)| layout.is_some() && group.is_none())
                    {
                        return Err(RenderError::MissingMaterialBindGroup(
                            material,
                            missing as u32 + 1,
                        ));
                    }
                    if !registered.shader_clipped && pass.signature.world_space {
                        return Err(RenderError::WorldMaterialRequiresShaderClip(material));
                    }
                    if vertex_count == 0 {
                        continue;
                    }
                    let scissor = if registered.shader_clipped {
                        None
                    } else {
                        if clip.shaped_chain != 0 {
                            return Err(RenderError::ShapedMaterialRequiresShaderClip(material));
                        }
                        let Some(scissor) = material_scissor(clip.rect, scale, pass.pixel_extent)
                        else {
                            continue;
                        };
                        Some(scissor)
                    };
                    let data = list
                        .material_payload(payload)
                        .ok_or(RenderError::InvalidDrawPayload)?;
                    let mut bytes = [0; 64];
                    bytes[..data.len()].copy_from_slice(data);
                    let key = BatchKey {
                        scissor,
                        vertex_count,
                        barrier: vertex_count != 4 || !registered.batchable,
                        ..BatchKey::quad(Pipeline::Custom(material.0), transform)
                    };
                    stats.custom_materials +=
                        u32::from(
                            geometry.push(key, bounds, clip, |_, clip| MaterialInstance {
                                bounds,
                                payload: bytemuck::cast(bytes),
                                clip,
                                payload_len: data.len() as u32,
                                opacity: unit_opacity(opacity),
                                reserved: 0,
                            }),
                        );
                }
                DrawCmd::PushClip(shape) => {
                    geometry.clips.push(clip);
                    if !hidden {
                        let contour = list
                            .resolve_clip(shape, snap)
                            .ok_or(RenderError::InvalidDrawPayload)?;
                        clip = geometry.clip_shape(
                            clip,
                            contour,
                            transform,
                            screen_scale,
                            limits.max_clip_paths,
                        )?;
                    }
                    stats.clip_changes += 1;
                }
                DrawCmd::PopClip => {
                    if geometry
                        .layers
                        .depths()
                        .is_some_and(|depths| geometry.clips.len() == depths[0])
                    {
                        return Err(RenderError::UnbalancedDrawList);
                    }
                    clip = geometry
                        .clips
                        .pop()
                        .ok_or(RenderError::UnbalancedDrawList)?;
                    stats.clip_changes += 1;
                }
                DrawCmd::PushTransform(id) => {
                    let local = list.transform(id).ok_or(RenderError::InvalidDrawPayload)?;
                    let mode = list
                        .transform_snap(id)
                        .ok_or(RenderError::InvalidDrawPayload)?;
                    geometry.transform_stack.push((transform, snap_mode));
                    if !hidden {
                        let world = if *local == IDENTITY {
                            geometry.transforms[transform]
                        } else {
                            let world = mul(geometry.transforms[transform], *local);
                            transform = geometry.intern_transform(world);
                            world
                        };
                        snap_mode = snap_mode.inherit(mode);
                        raster = scope_raster(world);
                        distance = glyph_distance(world, world_space);
                        snap = scope_snap(world, snap_mode);
                    }
                }
                DrawCmd::PopTransform => {
                    if geometry
                        .layers
                        .depths()
                        .is_some_and(|depths| geometry.transform_stack.len() == depths[1])
                    {
                        return Err(RenderError::UnbalancedDrawList);
                    }
                    (transform, snap_mode) = geometry
                        .transform_stack
                        .pop()
                        .ok_or(RenderError::UnbalancedDrawList)?;
                    if !hidden {
                        let world = geometry.transforms[transform];
                        raster = scope_raster(world);
                        distance = glyph_distance(world, world_space);
                        snap = scope_snap(world, snap_mode);
                    }
                }
                DrawCmd::PushLayer {
                    opacity,
                    blend_mode,
                    bounds,
                    color_matrix,
                } => {
                    geometry.push_layer(opacity, blend_mode, bounds, clip, transform, color_matrix);
                    GpuAdmissionResource::NestingDepth
                        .check(u64::from(geometry.layers.depth()), limits.max_nesting_depth)?;
                }
                DrawCmd::PopLayer => {
                    geometry.pop_layer()?;
                }
                DrawCmd::RenderSlot { id, bounds } => {
                    if pass.signature.sandbox.is_some() {
                        return Err(RenderError::SandboxHostDraw);
                    }
                    geometry.push_render_slot(id, bounds, clip, transform)?;
                }
                _ => return Err(RenderError::UnsupportedDrawCommand),
            }
        }
        if !geometry.clips.is_empty()
            || !geometry.transform_stack.is_empty()
            || geometry.layers.depths().is_some()
        {
            return Err(RenderError::UnbalancedDrawList);
        }
        geometry.finalize_layers(
            list,
            scale,
            pass.pixel_extent,
            pass.max_texture_dimension,
            previous_layers,
        )?;
        Ok(stats)
    }

    fn texture_flags(
        &self,
        id: TextureId,
        revisions: &mut ResourceRevisions,
    ) -> Result<u32, RenderError> {
        let slot = self
            .textures
            .get(&id)
            .ok_or(RenderError::MissingTexture(id))?;
        revisions.textures.entry(id).or_insert(PreparedTexture {
            geometry_revision: slot.geometry_revision,
            content_revision: slot.content_revision(),
            binding: None,
        });
        Ok(slot.flags)
    }
}

impl Geometry {
    fn check_sandbox_flux(&self, pass: &PreparedPass) -> Result<(), RenderError> {
        if let (Some(flux), Some(quota)) = (self.sandbox_flux, pass.signature.sandbox) {
            GpuAdmissionResource::SandboxPixelFlux.check(flux, quota.max_pixel_flux)?;
        }
        Ok(())
    }

    fn push_render_slot(
        &mut self,
        id: u32,
        bounds: Rect,
        clip: ClipState,
        transform: usize,
    ) -> Result<(), RenderError> {
        if self.layers.depths().is_some() {
            return Err(RenderError::RenderSlotInIsolatedLayer);
        }
        let Some(visible) = self.clipped_bounds(Bounds::from_rect(bounds), clip, transform) else {
            return Ok(());
        };
        let index = self.render_slots.len() as u32;
        self.render_slots.push(RenderSlotEntry {
            id,
            bounds,
            visible,
            clip_rect: clip.rect,
        });
        self.batcher.push(
            BatchKey::quad(Pipeline::RenderSlot(index), transform),
            visible,
        );
        self.instances.push_marker();
        Ok(())
    }

    fn intern_transform(&mut self, world: Matrix) -> usize {
        if world == IDENTITY {
            return 0;
        }
        let bits = bytemuck::cast::<_, [u32; 16]>(world).map(|bits| {
            if bits == (-0.0_f32).to_bits() {
                0
            } else {
                bits
            }
        });
        *self.transform_ids.entry(bits).or_insert_with(|| {
            let id = self.transforms.len();
            self.transforms.push(world);
            id
        })
    }

    #[inline]
    pub(super) fn clipped_bounds(
        &self,
        local: Bounds,
        clip: ClipState,
        transform: usize,
    ) -> Option<Bounds> {
        self.clipped_bounds_with_pad(local, clip, transform, 0.0)
    }

    #[inline]
    fn clipped_bounds_with_pad(
        &self,
        local: Bounds,
        clip: ClipState,
        transform: usize,
        pad: f32,
    ) -> Option<Bounds> {
        let clip = clip.rect;
        if local.is_empty() || clip.is_empty() {
            return None;
        }
        let mut mapped = if transform == 0 {
            if clip.min[0] <= local.min[0]
                && clip.min[1] <= local.min[1]
                && local.max[0] <= clip.max[0]
                && local.max[1] <= clip.max[1]
            {
                return Some(local);
            }
            local
        } else {
            let matrix = self.transforms[transform];
            if affine_xy(matrix) {
                transformed_bounds(local, matrix)?
            } else {
                visible_projected_bounds(local, matrix, clip)?
            }
        };
        let degenerate_world = self.world_bounds.is_some() && mapped.is_empty();
        if mapped.is_empty() && !degenerate_world {
            return None;
        }
        if pad != 0.0 {
            mapped.min = mapped.min.map(|edge| edge - pad);
            mapped.max = mapped.max.map(|edge| edge + pad);
        }
        if degenerate_world {
            // A line in surface XY can have area after the camera projects its depth.
            let visible = Bounds {
                min: std::array::from_fn(|axis| mapped.min[axis].max(clip.min[axis])),
                max: std::array::from_fn(|axis| mapped.max[axis].min(clip.max[axis])),
            };
            return (mapped.as_array().into_iter().all(f32::is_finite)
                && (0..2).all(|axis| visible.min[axis] <= visible.max[axis]))
            .then_some(visible);
        }
        let visible = mapped.intersection(clip);
        (!visible.is_empty()).then_some(visible)
    }

    #[inline]
    fn push<T: bytemuck::Pod>(
        &mut self,
        key: BatchKey,
        bounds: Rect,
        clip: ClipState,
        make: impl FnOnce(&mut Self, u32) -> T,
    ) -> bool {
        if bounds.width <= 0.0
            || bounds.height <= 0.0
            || ![bounds.x, bounds.y, bounds.width, bounds.height]
                .into_iter()
                .all(f32::is_finite)
        {
            return false;
        }
        let local = Bounds::from_rect(bounds);
        let Some(visible) = self.clipped_bounds(local, clip, key.transform) else {
            return false;
        };
        let ordering = key.scissor.map(|_| {
            // A hardware scissor stays in attachment pixels when a caller changes projection.
            // Use the unscissored geometry for overlap, and the clipped bound for layer sizing.
            transformed_bounds(local, self.transforms[key.transform])
                .filter(|bounds| {
                    !bounds.is_empty() && bounds.as_array().into_iter().all(f32::is_finite)
                })
                .unwrap_or(Bounds::UNBOUNDED)
        });
        self.push_visible(key, clip, visible, ordering, make);
        true
    }

    #[inline]
    fn push_visible<T: bytemuck::Pod>(
        &mut self,
        mut key: BatchKey,
        clip: ClipState,
        visible: Bounds,
        ordering: Option<Bounds>,
        make: impl FnOnce(&mut Self, u32) -> T,
    ) {
        if let Some(flux) = &mut self.sandbox_flux {
            let bounds = self.world_bounds.unwrap_or(visible);
            let scale = f64::from(self.sandbox_scale);
            let [x, y] = bounds
                .min
                .map(|edge| (f64::from(edge) * scale).floor() as u32);
            let [right, bottom] = bounds
                .max
                .map(|edge| (f64::from(edge) * scale).ceil() as u32);
            let [width, height] = [right.saturating_sub(x), bottom.saturating_sub(y)];
            if self.world_bounds.is_none() {
                key.scissor = Some([x, y, width, height]);
            }
            *flux = flux.saturating_add(
                (u64::from(width) * u64::from(height))
                    .saturating_mul(u64::from(self.sandbox_samples)),
            );
        }
        let scope = self.layers.scope();
        if scope != 0 {
            self.emit_pending_layer_composites();
            key.scope = scope;
            self.layers.include(visible);
        }
        key.non_planar_transform =
            key.transform != 0 && non_planar_transform(self.transforms[key.transform]);
        // Keep paint order when surface XY cannot describe overlap in the camera projection.
        let ordering = if self.world_bounds.is_some() && ordering.unwrap_or(visible).is_empty() {
            Some(clip.rect)
        } else {
            ordering
        };
        if let Some(ordering) = ordering {
            self.batcher
                .push_with_visible_bounds(key, ordering, visible);
        } else {
            self.batcher.push(key, visible);
        }
        let clip = if matches!(key.pipeline, Pipeline::Custom(_)) {
            self.materialize_clip(clip.chain)
        } else {
            self.materialize_clip_for_bounds(clip, ordering.unwrap_or(visible))
        };
        let instance = make(self, clip);
        self.instances.push(&instance);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn whole_prepare_hit_keeps_a_recently_used_page_ahead_of_a_colder_page() {
        use fret_render::UiSurface;

        let (adapter, device, queue) = super::super::noop_device();
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let target = super::super::PassTargetKey::new(wgpu::TextureFormat::Rgba8Unorm);
        renderer
            .pipelines
            .insert(target, renderer.shaders.pipelines(&device, target));
        renderer.atlas.max_page_extent = 32;
        renderer.set_glyph_atlas_budget(GlyphAtlasBudget {
            max_pages: 2,
            max_bytes: 2 * 32 * 32,
        });
        let surface = UiSurface::Offscreen {
            width: 64.0,
            height: 64.0,
            scale_factor: 1.0,
        };
        let list = || {
            let icon = Icon::new([fret_render::IconPath::new(
                "M0 0H24V24H0Z",
                fret_render::IconStyle::Fill,
            )]);
            let mut list = DrawList::new();
            list.push_icon(&icon, Rect::new(0.0, 0.0, 30.0, 30.0), Color::WHITE);
            list
        };
        let hot = list();
        let cold = list();
        let incoming = list();
        let mut hot_pass = renderer.create_pass_state();
        let mut cold_pass = renderer.create_pass_state();
        let prepare = |renderer: &mut WgpuUiRenderer, state: &mut crate::UiPassState, list| {
            renderer
                .prepare(state, &queue, list, target, surface)
                .unwrap()
        };
        assert_eq!(
            prepare(&mut renderer, &mut hot_pass, &hot).atlas_rasterizations,
            1
        );
        assert_eq!(
            prepare(&mut renderer, &mut cold_pass, &cold).atlas_rasterizations,
            1
        );
        assert_eq!(
            prepare(&mut renderer, &mut hot_pass, &hot).instance_upload_bytes,
            0
        );
        assert!(hot_pass.prepared.as_ref().unwrap().whole_prepare_hit);
        hot_pass.clear_glyph_pins();
        cold_pass.clear_glyph_pins();

        let mut probe = renderer.create_pass_state();
        assert_eq!(
            prepare(&mut renderer, &mut probe, &incoming).glyph_evictions,
            1
        );
        assert_eq!(
            prepare(&mut renderer, &mut probe, &hot).atlas_rasterizations,
            0
        );
        assert_eq!(
            prepare(&mut renderer, &mut probe, &cold).atlas_rasterizations,
            1
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn simple_and_decorated_quads_sort_together_and_keep_overlap_order() {
        use fret_render::{Corners, QuadPaint, UiSurface};

        let (adapter, device, queue) = super::super::noop_device();
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let mut state = renderer.create_pass_state();
        let target = super::super::PassTargetKey::new(wgpu::TextureFormat::Rgba8Unorm);
        renderer
            .pipelines
            .insert(target, renderer.shaders.pipelines(&device, target));
        let surface = UiSurface::Offscreen {
            width: 128.0,
            height: 128.0,
            scale_factor: 1.0,
        };
        let mut list = DrawList::new();
        for (x, paint) in [
            (0.0, QuadPaint::default()),
            (
                16.0,
                QuadPaint {
                    corners: Corners::all(4.0),
                    ..Default::default()
                },
            ),
            (20.0, QuadPaint::default()),
            (
                40.0,
                QuadPaint {
                    border_color: Color::WHITE,
                    ..Default::default()
                },
            ),
        ] {
            list.push_quad(
                Rect::new(x, 0.0, 8.0, 8.0),
                Color::WHITE,
                Default::default(),
                0.5,
                paint,
            );
        }
        let stats = renderer
            .prepare(&mut state, &queue, &list, target, surface)
            .unwrap();

        assert_eq!((stats.quad_instances, stats.draw_calls), (4, 3));
        assert_eq!(state.geometry.batcher.permutation, [0, 3, 1, 2]);
        assert_eq!(
            state
                .geometry
                .batcher
                .batches
                .iter()
                .map(|batch| batch.key.pipeline)
                .collect::<Vec<_>>(),
            [Pipeline::SimpleQuad, Pipeline::Quad, Pipeline::SimpleQuad]
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn clipped_out_space_never_becomes_an_empty_atlas_entry() {
        use fret_render::{ClipShape, GlyphKey, UiSurface, font_resolver};

        let (adapter, device, queue) = super::super::noop_device();
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let mut state = renderer.create_pass_state();
        let font = font_test_data::AHEM;
        let fonts = font_resolver(|_| {
            Some(FontSource {
                data: font,
                index: 0,
                normalized_coords: &[],
                embolden: false,
                skew_degrees: None,
            })
        });
        use skrifa::MetadataProvider;
        let space = skrifa::FontRef::from_index(font, 0)
            .unwrap()
            .charmap()
            .map(' ')
            .unwrap_or_default()
            .to_u32() as u16;
        let mut list = DrawList::new();
        list.push(DrawCmd::PushClip(ClipShape::rect(Rect::new(
            0.0, 0.0, 32.0, 24.0,
        ))));
        let mut shifted = IDENTITY;
        shifted[3][0] = 112.0;
        list.push_transform(shifted);
        list.push_glyph_run(
            &[PositionedGlyph {
                key: GlyphKey {
                    font_id: 0,
                    glyph_id: space,
                    size_px_q4: 16 * 16,
                },
                x: 8.0,
                y: 30.0,
            }],
            Color::WHITE,
        );
        list.push(DrawCmd::PopTransform);
        list.push(DrawCmd::PopClip);
        let DrawCmd::PushTransform(transform) = list.commands()[1] else {
            unreachable!()
        };
        let target = super::super::PassTargetKey::new(wgpu::TextureFormat::Rgba8Unorm);
        // The NOOP adapter has no reported color formats.
        renderer
            .pipelines
            .insert(target, renderer.shaders.pipelines(&device, target));
        let surface = UiSurface::Offscreen {
            width: 128.0,
            height: 128.0,
            scale_factor: 1.0,
        };
        let stats = renderer
            .prepare_with_resolver(&mut state, &queue, &list, target, surface, &fonts)
            .unwrap();
        assert_eq!(
            (
                stats.glyph_instances,
                stats.atlas_rasterizations,
                stats.atlas_upload_bytes
            ),
            (0, 0, 0)
        );

        *list.transform_mut(transform).unwrap() = IDENTITY;
        assert!(matches!(
            renderer.prepare(&mut state, &queue, &list, target, surface),
            Err(RenderError::MissingFont(0))
        ));

        // Once a visible pen is resolved, its empty raster may be reused without a resolver.
        list.glyphs_mut()[0].y = 20.0;
        renderer
            .prepare_with_resolver(&mut state, &queue, &list, target, surface, &fonts)
            .unwrap();
        list.glyphs_mut()[0].x = 10.0;
        assert_eq!(
            renderer
                .prepare(&mut state, &queue, &list, target, surface)
                .unwrap()
                .glyph_instances,
            0
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recycling_one_atlas_page_forgets_its_glyphs_and_icons_and_keeps_pinned_tiles() {
        use fret_render::{GlyphKey, IconPath, IconStyle, UiSurface, font_resolver};

        use crate::UiPassState;

        let (adapter, device, queue) = super::super::noop_device();
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let target = super::super::PassTargetKey::new(wgpu::TextureFormat::Rgba8Unorm);
        renderer
            .pipelines
            .insert(target, renderer.shaders.pipelines(&device, target));
        renderer.atlas.max_page_extent = 32;
        renderer.set_glyph_atlas_budget(GlyphAtlasBudget {
            max_pages: 2,
            max_bytes: 2 * 32 * 32,
        });
        let surface = UiSurface::Offscreen {
            width: 64.0,
            height: 64.0,
            scale_factor: 1.0,
        };
        let data = font_test_data::AHEM;
        use skrifa::MetadataProvider;
        let font = skrifa::FontRef::from_index(data, 0).unwrap();
        let mut pinned = renderer.create_pass_state();
        let mut work = renderer.create_pass_state();
        let fonts = font_resolver(|_| {
            Some(FontSource {
                data,
                index: 0,
                normalized_coords: &[],
                embolden: false,
                skew_degrees: None,
            })
        });
        let first = DrawList::new();
        let scope = first.font_scope();
        let text = |glyph: char, size: u16| {
            let mut list = DrawList::new();
            list.set_font_scope(scope);
            list.push_glyph_run(
                &[PositionedGlyph {
                    key: GlyphKey {
                        font_id: 0,
                        glyph_id: font.charmap().map(glyph).unwrap_or_default().to_u32() as u16,
                        size_px_q4: size * 16,
                    },
                    x: 8.0,
                    y: 32.0,
                }],
                Color::WHITE,
            );
            list
        };
        let pinned_text = text('A', 28);
        let mut old = text('B', 12);
        let icon = Icon::new([IconPath::new("M0 0H24V24H0Z", IconStyle::Fill)]);
        old.push_icon(&icon, Rect::new(40.0, 20.0, 8.0, 8.0), Color::WHITE);
        let prepare = |renderer: &mut WgpuUiRenderer, state: &mut UiPassState, list: &DrawList| {
            renderer
                .prepare_with_resolver(state, &queue, list, target, surface, &fonts)
                .unwrap()
        };
        assert_eq!(
            prepare(&mut renderer, &mut pinned, &pinned_text).glyph_instances,
            1
        );
        assert_eq!(prepare(&mut renderer, &mut work, &old).glyph_instances, 2);
        assert_eq!(renderer.glyph_atlas_page_count(), 2);
        assert_eq!(
            prepare(&mut renderer, &mut work, &text('C', 28)).glyph_evictions,
            1
        );

        let mut probe = renderer.create_pass_state();
        assert_eq!(
            renderer
                .prepare(&mut probe, &queue, &pinned_text, target, surface)
                .unwrap()
                .atlas_rasterizations,
            0
        );
        assert!(matches!(
            renderer.prepare(&mut work, &queue, &old, target, surface),
            Err(RenderError::MissingFont(0))
        ));
        let replaced = prepare(&mut renderer, &mut work, &old);
        assert_eq!(
            (replaced.glyph_instances, replaced.atlas_rasterizations),
            (2, 2)
        );
        assert_eq!(renderer.glyph_atlas_page_count(), 2);
    }
    use bytemuck::Zeroable;
    use fret_render::BlendMode;

    #[test]
    fn scissored_materials_use_unclipped_overlap_and_keep_clipped_trace_bounds() {
        let mut geometry = Geometry::default();
        geometry.transforms.push(IDENTITY);
        let viewport = ClipState::new(Bounds::from_rect(Rect::new(0.0, 0.0, 64.0, 64.0)));
        let quad = BatchKey::quad(Pipeline::SimpleQuad, 0);
        let unrelated = Rect::new(48.0, 0.0, 8.0, 8.0);
        assert!(geometry.push(quad, unrelated, viewport, |_, _| QuadInstance::zeroed()));

        let clips = [
            Rect::new(32.0, 0.0, 8.0, 8.0),
            Rect::new(32.0, 0.0, 16.0, 8.0),
        ];
        for clip in clips {
            let clip = ClipState::new(Bounds::from_rect(clip));
            let key = BatchKey {
                scissor: material_scissor(clip.rect, 1.0, [64; 2]),
                ..BatchKey::quad(Pipeline::Custom(0), 0)
            };
            let bounds = Rect::new(0.0, 0.0, 48.0, 8.0);
            assert!(geometry.push(key, bounds, clip, |_, _| MaterialInstance::zeroed()));
        }

        // A replay translated 32 pixels right exposes both materials behind the final quad.
        let foreground = Rect::new(0.0, 0.0, 8.0, 8.0);
        assert!(geometry.push(quad, foreground, viewport, |_, _| QuadInstance::zeroed()));
        geometry.batcher.finish();

        assert_eq!(geometry.batcher.permutation, [0, 1, 2, 3]);
        assert_eq!(
            geometry
                .batcher
                .trace()
                .map(|entry| entry.bounds)
                .collect::<Vec<_>>(),
            [clips[0], clips[1], foreground]
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn coplanar_world_quads_batch_across_local_transforms() {
        use fret_render::UiSurface;

        let (adapter, device, queue) = super::super::noop_device();
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let target = super::super::PassTargetKey::new(wgpu::TextureFormat::Rgba8Unorm);
        renderer
            .pipelines
            .insert(target, renderer.shaders.pipelines(&device, target));
        let mut state = renderer.create_pass_state();
        let surface = UiSurface::WorldSpace3D {
            width: 128.0,
            height: 128.0,
            pixels_per_unit: 1.0,
            raster_scale: 1.0,
            model_matrix: IDENTITY,
        };
        let mut shift = IDENTITY;
        shift[3][0] = 64.0;
        let commands = |transform| {
            let mut list = DrawList::new();
            for y in [8.0, 24.0] {
                for transform in [IDENTITY, transform] {
                    list.push_transform(transform);
                    list.push_quad(
                        Rect::new(8.0, y, 8.0, 8.0),
                        Color::WHITE,
                        Default::default(),
                        0.5,
                        Default::default(),
                    );
                    list.push(DrawCmd::PopTransform);
                }
            }
            list
        };

        let stats = renderer
            .prepare(&mut state, &queue, &commands(shift), target, surface)
            .unwrap();
        assert_eq!((stats.quad_instances, stats.draw_calls), (4, 2));
        assert_eq!(state.geometry.batcher.permutation, [0, 2, 1, 3]);

        shift[3][2] = 1.0;
        let stats = renderer
            .prepare(&mut state, &queue, &commands(shift), target, surface)
            .unwrap();
        assert_eq!((stats.quad_instances, stats.draw_calls), (4, 4));
        assert_eq!(state.geometry.batcher.permutation, [0, 1, 2, 3]);
    }

    #[test]
    fn w2a_slot_splits_nonoverlapping_reorder_segments_without_an_instance() {
        let mut geometry = Geometry::default();
        geometry.transforms.push(IDENTITY);
        let extent = Bounds::from_rect(Rect::new(0.0, 0.0, 128.0, 128.0));
        let clip = ClipState::new(extent);
        let quad = BatchKey::quad(Pipeline::Quad, 0);
        let sprite = BatchKey::quad(Pipeline::Sprite(4), 0);
        let first = Rect::new(0.0, 0.0, 16.0, 16.0);
        let slot = Rect::new(32.0, 0.0, 16.0, 16.0);
        let last = Rect::new(64.0, 0.0, 16.0, 16.0);
        assert!(geometry.push(quad, first, clip, |_, _| QuadInstance::zeroed()));
        assert!(geometry.push(sprite, first, clip, |_, _| ImageInstance::zeroed()));
        geometry.push_render_slot(9, slot, clip, 0).unwrap();
        assert!(geometry.push(quad, last, clip, |_, _| QuadInstance::zeroed()));
        geometry.batcher.finish();

        let batches = &geometry.batcher.batches;
        let pipelines: Vec<_> = batches.iter().map(|batch| batch.key.pipeline).collect();
        assert_eq!(
            pipelines,
            [
                Pipeline::Quad,
                Pipeline::Sprite(4),
                Pipeline::RenderSlot(0),
                Pipeline::Quad
            ]
        );
        assert_eq!(geometry.render_slots[0].id, 9);
        assert_eq!(geometry.instances.pack(batches), 3 * 64);
        assert_eq!(geometry.instances.range(3, 1), 2..3);
        assert!(geometry.gpu_clips.is_empty());
    }

    #[test]
    fn w2a_slot_inside_even_a_hidden_layer_is_an_error() {
        let rect = Rect::new(0.0, 0.0, 10.0, 10.0);
        let clip = ClipState::new(Bounds::from_rect(rect));
        let mut geometry = Geometry::default();
        geometry.push_layer(0.0, BlendMode::SrcOver, rect, clip, 0, None);
        assert!(matches!(
            geometry.push_render_slot(4, rect, clip, 0),
            Err(RenderError::RenderSlotInIsolatedLayer)
        ));
    }

    #[test]
    fn w2a_fully_behind_slot_never_enqueues_a_callback() {
        let mut geometry = Geometry::default();
        let mut perspective = IDENTITY;
        perspective[0][3] = -0.01;
        geometry.transforms.extend([IDENTITY, perspective]);
        let surface = ClipState::new(Bounds::from_rect(Rect::new(0.0, 0.0, 128.0, 128.0)));
        geometry
            .push_render_slot(1, Rect::new(101.0, 5.0, 20.0, 16.0), surface, 1)
            .unwrap();
        assert!(geometry.render_slots.is_empty());
        geometry
            .push_render_slot(2, Rect::new(5.0, 5.0, 110.0, 16.0), surface, 1)
            .unwrap();
        assert_eq!(geometry.render_slots.len(), 1);
        assert_eq!(geometry.render_slots[0].id, 2);
    }

    #[test]
    fn w2a_bounds_keep_quads_crossing_the_surface_near_plane() {
        let mut geometry = Geometry::default();
        let mut perspective = IDENTITY;
        perspective[0][3] = -0.01;
        geometry.transforms.extend([IDENTITY, perspective]);
        let local = Bounds::from_rect(Rect::new(5.0, 5.0, 110.0, 16.0));
        let surface = ClipState::new(Bounds::from_rect(Rect::new(0.0, 0.0, 128.0, 128.0)));
        let crossing = geometry.clipped_bounds(local, surface, 1).unwrap();
        assert!(crossing.min[0] > local.min[0] && crossing.min[1] > local.min[1]);
        assert_eq!(crossing.max, surface.rect.max);
        let front = Bounds::from_rect(Rect::new(5.0, 5.0, 20.0, 16.0));
        let mapped = geometry.clipped_bounds(front, surface, 1).unwrap();
        assert!(mapped.min[0] > front.min[0] && mapped.max[0] > front.max[0]);
        let behind = Bounds::from_rect(Rect::new(101.0, 5.0, 20.0, 16.0));
        assert_eq!(geometry.clipped_bounds(behind, surface, 1), None);
    }
}
