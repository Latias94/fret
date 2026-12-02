//! Extract drawable instances, bounds, and batching barriers from a draw list.

use std::sync::{Arc, PoisonError};

use fret_render::{Color, DrawCmd, DrawList, FontSource, Rect, TextureId, UvRect};

use super::instances::{
    GlyphInstance, ImageInstance, MaterialInstance, QuadInstance, unit_opacity,
};
use super::snap::{glyph_raster, material_scissor, screen_snap};
use super::{
    BackdropDraw, BatchKey, Bounds, ClipState, FrameStats, Geometry, IDENTITY, LayerState, Matrix,
    Pipeline, PreparedPass, RenderError, ResourceRevisions, WgpuUiRenderer, mul, quad_style,
    transformed_bounds,
};

impl WgpuUiRenderer {
    pub(super) fn collect<'a>(
        &mut self,
        geometry: &mut Geometry,
        list: &DrawList,
        (pass, previous_layers): (&mut PreparedPass, Option<&LayerState>),
        revisions: &mut ResourceRevisions,
        fonts: &impl Fn(u32) -> Option<FontSource<'a>>,
        pins: &mut Vec<Arc<()>>,
    ) -> Result<FrameStats, RenderError> {
        let (width, height) = pass.signature.logical_size;
        let scale = pass.signature.scale;
        let mut stats = FrameStats::default();
        geometry.batcher.begin();
        geometry.instances.clear();
        geometry.gpu_clips.clear();
        geometry.clips.clear();
        geometry.clip_records.clear();
        geometry.transforms.clear();
        geometry.transforms.push(IDENTITY);
        geometry.transform_ids.clear();
        geometry.transform_stack.clear();
        geometry.layers.clear();
        geometry.backdrops.clear();
        let font_scope = list.font_scope();
        let mut transform = 0;
        let surface_clip = ClipState::new(Bounds::from_rect(Rect::new(0.0, 0.0, width, height)));
        let mut clip = surface_clip;
        let world_space = pass.signature.world_space;
        let snap_screen = pass.signature.snap_screen;
        let mut raster = glyph_raster(scale, IDENTITY, world_space);
        let screen_snap = |matrix| snap_screen.then(|| screen_snap(scale, matrix)).flatten();
        let mut snap = screen_snap(IDENTITY);
        for cmd in list.commands() {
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
                    let key = BatchKey::quad(Pipeline::Quad, transform);
                    if !projected && paint.is_none() && border_width == Default::default() {
                        stats.quad_instances +=
                            u32::from(geometry.push(key, bounds, clip, |_, clip| QuadInstance {
                                bounds,
                                fill: fill.to_array(),
                                effects: quad_style::plain_quad_style(opacity),
                                meta: [clip, 0, 0, 0],
                            }));
                        continue;
                    }
                    let paint = paint
                        .map(|id| {
                            list.quad_paint(id)
                                .copied()
                                .ok_or(RenderError::InvalidDrawPayload)
                        })
                        .transpose()?
                        .unwrap_or_default();
                    let decoration = if let Some(id) = paint.decoration {
                        let data = list.decoration(id).ok_or(RenderError::InvalidDecoration)?;
                        let ring_visible = data.ring_width > 0.0
                            && data.ring_color.a > 0.0
                            && geometry
                                .clipped_bounds(Bounds::from_rect(bounds), clip, transform)
                                .is_some();
                        let ring_scale = snap
                            .map(|snap| snap.density())
                            .and_then(|[x, y]| (x == y && x.is_finite() && x > 0.0).then_some(x));
                        Some((data, ring_visible, ring_scale))
                    } else {
                        None
                    };
                    let style = quad_style::pack_quad_style(
                        paint.border_color,
                        border_width,
                        paint.corners,
                        paint.shadow_blur,
                        opacity,
                        decoration,
                        projected,
                    );
                    let cull_clip = if style.has_ring() { surface_clip } else { clip };
                    if let Some(visible) = style
                        .padded_bounds(bounds, scale, &geometry.transforms[transform])
                        .and_then(|visual| geometry.clipped_bounds(visual, cull_clip, transform))
                    {
                        geometry.push_visible(key, clip, visible, |geometry, clip| {
                            let contour = style
                                .contour
                                .as_ref()
                                .map_or(0, |record| geometry.instances.extra(record));
                            let decoration = style
                                .decoration
                                .as_ref()
                                .map_or(0, |record| geometry.instances.extra(record));
                            QuadInstance {
                                bounds,
                                fill: fill.to_array(),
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
                } => {
                    if pass.signature.snap_screen
                        && radius.is_finite()
                        && radius > 0.0
                        && opacity > 0.0
                    {
                        if let Some(snap) = snap {
                            bounds = snap.rect(bounds);
                        }
                        let clip = geometry.texture_clip(clip, bounds, corners, transform);
                        if let Some(visible) =
                            geometry.clipped_bounds(Bounds::from_rect(bounds), clip, transform)
                        {
                            let draw = BackdropDraw::new(visible, radius, scale);
                            let key = BatchKey::quad(
                                Pipeline::Backdrop(geometry.backdrops.len() as u32),
                                transform,
                            );
                            geometry.backdrops.push(draw);
                            geometry.layers.include_backdrop(draw.sample_bounds);
                            geometry.push_visible(key, clip, visible, |_, clip| {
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
                    let mut flags = self.texture_flags(texture, revisions)?;
                    if sprite && let Some(fit) = paint.and_then(|id| list.texture_fit(id)) {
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
                    let clip = geometry.texture_clip(clip, bounds, paint.corners, transform);
                    let pipeline = if sprite {
                        Pipeline::Sprite(texture.0)
                    } else {
                        Pipeline::External(texture.0)
                    };
                    let pushed = geometry.push(
                        BatchKey::quad(pipeline, transform),
                        bounds,
                        clip,
                        |geometry, clip| {
                            let mut image = ImageInstance::new(bounds, tint, uv, clip, flags);
                            if sprite && let Some(insets) = paint.nine_slice {
                                let insets = insets.sanitized();
                                let widths = [insets.left, insets.right, insets.top, insets.bottom];
                                if widths != [0.0; 4] {
                                    image.meta[2] = geometry.instances.extra(&widths);
                                    image.meta[3] = insets.inset_scale.to_bits();
                                }
                            }
                            image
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
                    let color = color.to_array();
                    let clipped_bounds = |geometry: &Geometry, bounds| {
                        geometry.clipped_bounds(Bounds::from_rect(bounds), clip, transform)
                    };
                    let mut emit = |geometry: &mut Geometry,
                                    tile: Option<crate::atlas::Tile>,
                                    clipped: Option<Bounds>| {
                        if let (Some(tile), Some(clipped)) = (tile, clipped) {
                            let mask_kind = if tint_color_glyphs
                                && tile.mask_kind == crate::atlas::GlyphMaskKind::ColorBitmap
                            {
                                crate::atlas::GlyphMaskKind::ColorTintMask
                            } else {
                                tile.mask_kind
                            };
                            geometry.push_visible(
                                BatchKey::quad(Pipeline::Glyph(tile.page), transform),
                                clip,
                                clipped,
                                |_, clip| GlyphInstance {
                                    bounds: tile.bounds,
                                    color,
                                    meta: [
                                        clip,
                                        tile.texels[0],
                                        tile.texels[1],
                                        u32::from(mask_kind as u8),
                                    ],
                                },
                            );
                            stats.glyph_instances += 1;
                        }
                    };
                    match source {
                        fret_render::GlyphRunSource::Text { start, count } => {
                            let start = start as usize;
                            let glyphs = list
                                .glyphs()
                                .get(start..start.saturating_add(count as usize))
                                .ok_or(RenderError::InvalidGlyphRange)?;
                            pass.consulted_atlas |= !glyphs.is_empty();
                            if clip.rect.is_empty() {
                                continue;
                            }
                            for &glyph in glyphs {
                                let glyph = fret_render::PositionedGlyph {
                                    x: glyph.x + offset[0],
                                    y: glyph.y + offset[1],
                                    ..glyph
                                };
                                let mut clipped = None;
                                let tile = self.atlas.tile(
                                    &self.device,
                                    (font_scope, glyph, stroke_width),
                                    raster,
                                    fonts,
                                    pins,
                                    |bounds| {
                                        clipped = clipped_bounds(geometry, bounds);
                                        clipped.is_some()
                                    },
                                )?;
                                emit(geometry, tile, clipped);
                            }
                        }
                        fret_render::GlyphRunSource::Icon { index, mut bounds } => {
                            let icon = list
                                .icons()
                                .get(index as usize)
                                .ok_or(RenderError::InvalidGlyphRange)?;
                            bounds = icon.fit_rect(bounds);
                            let density =
                                snap.map_or([raster.scale * raster.zoom; 2], |snap| snap.density());
                            if let Some(snap) = snap {
                                bounds = snap.rect(bounds);
                            }
                            pass.consulted_atlas = true;
                            if clip.rect.is_empty() {
                                continue;
                            }
                            let mut clipped = None;
                            let tile = self.atlas.icon_tile(
                                &self.device,
                                icon,
                                bounds,
                                density,
                                pins,
                                |bounds| {
                                    clipped = clipped_bounds(geometry, bounds);
                                    clipped.is_some()
                                },
                            )?;
                            emit(geometry, tile, clipped);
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
                        pipeline: Pipeline::Custom(material.0),
                        scope: geometry.layers.scope(),
                        transform,
                        scissor,
                        vertex_count,
                        barrier: vertex_count != 4 || !registered.batchable,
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
                        clip = geometry.clip_shape(clip, shape.resolve(snap), transform);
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
                    geometry.transform_stack.push(transform);
                    if !hidden && *local != IDENTITY {
                        let world = mul(geometry.transforms[transform], *local);
                        transform = geometry.intern_transform(world);
                        raster = glyph_raster(scale, world, world_space);
                        snap = screen_snap(world);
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
                    transform = geometry
                        .transform_stack
                        .pop()
                        .ok_or(RenderError::UnbalancedDrawList)?;
                    if !hidden {
                        let world = geometry.transforms[transform];
                        raster = glyph_raster(scale, world, world_space);
                        snap = screen_snap(world);
                    }
                }
                DrawCmd::PushLayer {
                    opacity,
                    blend_mode,
                    bounds,
                } => {
                    geometry.push_layer(opacity, blend_mode, bounds, clip, transform);
                }
                DrawCmd::PopLayer => {
                    geometry.pop_layer(pass, previous_layers)?;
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
        revisions.textures.insert((id, slot.revision));
        Ok(slot.flags)
    }
}

impl Geometry {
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
        let clip = clip.rect;
        if local.is_empty() {
            return None;
        }
        let mapped = if transform == 0 {
            if clip.min[0] <= local.min[0]
                && clip.min[1] <= local.min[1]
                && local.max[0] <= clip.max[0]
                && local.max[1] <= clip.max[1]
            {
                return Some(local);
            }
            local
        } else {
            transformed_bounds(local, self.transforms[transform]).unwrap_or(clip)
        };
        if clip.is_empty() || mapped.is_empty() {
            return None;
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
        let Some(visible) = self.clipped_bounds(Bounds::from_rect(bounds), clip, key.transform)
        else {
            return false;
        };
        self.push_visible(key, clip, visible, make);
        true
    }

    #[inline]
    fn push_visible<T: bytemuck::Pod>(
        &mut self,
        mut key: BatchKey,
        clip: ClipState,
        visible: Bounds,
        make: impl FnOnce(&mut Self, u32) -> T,
    ) {
        let scope = self.layers.scope();
        if scope != 0 {
            self.emit_pending_layer_composites();
            key.scope = scope;
            self.layers.include(visible);
        }
        self.batcher.push(key, visible);
        let clip = self.materialize_clip(clip.chain);
        let instance = make(self, clip);
        self.instances.push(&instance);
    }
}
