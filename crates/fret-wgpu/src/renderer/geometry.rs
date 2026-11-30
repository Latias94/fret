//! Extract drawable instances, bounds, and batching barriers from a draw list.

use std::sync::{Arc, PoisonError};

use fret_render::{DrawCmd, DrawList, FontSource, Rect, TextureId};

use super::snap::{ScreenSnapContext, glyph_raster, material_scissor};
use super::{
    BackdropDraw, BatchKey, Bounds, ClipState, FrameStats, Geometry, IDENTITY, Matrix, Pipeline,
    PreparedPass, QuadInstance, RenderError, ResourceRevisions, WgpuUiRenderer, layers, mul,
    quad_style, transformed_bounds,
};

impl WgpuUiRenderer {
    pub(super) fn collect<'a>(
        &mut self,
        geometry: &mut Geometry,
        list: &DrawList,
        pass: &mut PreparedPass,
        revisions: &mut ResourceRevisions,
        fonts: &impl Fn(u32) -> Option<FontSource<'a>>,
        pins: &mut Vec<Arc<()>>,
    ) -> Result<FrameStats, RenderError> {
        let (width, height) = pass.signature.logical_size;
        let scale = pass.signature.scale;
        let mut stats = FrameStats::default();
        geometry.batcher.begin();
        geometry.instances.clear();
        geometry.auxiliary.clear();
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
        let screen_snap = |matrix| {
            snap_screen
                .then(|| ScreenSnapContext::for_transform(scale, matrix))
                .flatten()
        };
        let mut snap = screen_snap(IDENTITY);
        for cmd in list.commands() {
            if geometry.layers.is_hidden()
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
                    border_color,
                    mut border_width,
                    corners,
                    shadow_blur,
                    decoration,
                    opacity,
                } => {
                    if let Some(snap) = snap {
                        bounds = snap.rect(bounds);
                        border_width = snap.border(border_width);
                    }
                    let projected = transform != 0 || pass.signature.world_space;
                    let key = BatchKey::quad(Pipeline::Quad, transform);
                    if !projected
                        && decoration.is_none()
                        && shadow_blur == 0.0
                        && corners == Default::default()
                        && border_width == Default::default()
                    {
                        let params = quad_style::plain_quad_style(fill, opacity);
                        stats.quad_instances += u32::from(geometry.push(key, bounds, params, clip));
                        continue;
                    }
                    let decoration = if let Some(id) = decoration {
                        let data = list.decoration(id).ok_or(RenderError::InvalidDecoration)?;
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
                        [fill, border_color],
                        border_width,
                        corners,
                        shadow_blur,
                        opacity,
                        decoration,
                        projected,
                    );
                    let cull_clip = if style.has_ring() { surface_clip } else { clip };
                    if let Some(visible) = style
                        .padded_bounds(bounds, scale, &geometry.transforms[transform])
                        .and_then(|visual| geometry.clipped_bounds(visual, cull_clip, transform))
                    {
                        geometry.push_visible(key, bounds, style.params, clip, visible);
                        if let Some(decoration) = style.decoration {
                            geometry.decorate(decoration);
                        }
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
                            let mut params = [[0.0; 4]; 5];
                            params[0][3] = opacity.min(1.0);
                            geometry.push_visible(key, bounds, params, clip, visible);
                        }
                    }
                }
                DrawCmd::Sprite {
                    mut bounds,
                    texture,
                    uv,
                    tint,
                    corners,
                    nine_slice,
                } => {
                    if let Some(snap) = snap {
                        bounds = snap.rect(bounds);
                    }
                    let flags = self.texture_flags(texture, revisions)?;
                    let insets = nine_slice.unwrap_or_default().sanitized();
                    let params = [
                        tint.to_array(),
                        [uv.u0, uv.v0, uv.u1, uv.v1],
                        [insets.left, insets.right, insets.top, insets.bottom],
                        [flags, insets.inset_scale, 0.0, 0.0],
                        [0.0; 4],
                    ];
                    let clip = geometry.texture_clip(clip, bounds, corners, transform);
                    stats.sprite_instances += u32::from(geometry.push(
                        BatchKey::quad(Pipeline::Sprite(texture.0), transform),
                        bounds,
                        params,
                        clip,
                    ));
                }
                DrawCmd::ExternalTexture {
                    mut bounds,
                    texture,
                    uv,
                    tint,
                    corners,
                } => {
                    if let Some(snap) = snap {
                        bounds = snap.rect(bounds);
                    }
                    let flags = self.texture_flags(texture, revisions)?;
                    let params = [
                        tint.to_array(),
                        [uv.u0, uv.v0, uv.u1, uv.v1],
                        [flags, 0.0, 0.0, 0.0],
                        [0.0; 4],
                        [0.0; 4],
                    ];
                    let clip = geometry.texture_clip(clip, bounds, corners, transform);
                    stats.external_textures += u32::from(geometry.push(
                        BatchKey::quad(Pipeline::External(texture.0), transform),
                        bounds,
                        params,
                        clip,
                    ));
                }
                DrawCmd::GlyphRun { source, color } => {
                    let color = color.to_array();
                    let clipped_bounds = |geometry: &Geometry, bounds| {
                        geometry.clipped_bounds(Bounds::from_rect(bounds), clip, transform)
                    };
                    let mut emit = |geometry: &mut Geometry,
                                    tile: Option<crate::atlas::Tile>,
                                    clipped: Option<Bounds>| {
                        if let (Some(tile), Some(clipped)) = (tile, clipped) {
                            let params = [
                                color,
                                tile.uv,
                                [f32::from(tile.mask_kind as u8), 0.0, 0.0, 0.0],
                                [0.0; 4],
                                [0.0; 4],
                            ];
                            geometry.push_visible(
                                BatchKey::quad(Pipeline::Glyph(tile.page), transform),
                                tile.bounds,
                                params,
                                clip,
                                clipped,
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
                                let mut clipped = None;
                                let tile = self.atlas.tile(
                                    &self.device,
                                    (font_scope, glyph),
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
                            if let Some(snap) = snap {
                                bounds = snap.rect(bounds);
                            }
                            let icon = list
                                .icons()
                                .get(index as usize)
                                .ok_or(RenderError::InvalidGlyphRange)?;
                            pass.consulted_atlas = true;
                            if clip.rect.is_empty() {
                                continue;
                            }
                            let mut clipped = None;
                            let tile = self.atlas.icon_tile(
                                &self.device,
                                icon,
                                bounds,
                                raster,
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
                    uniform_bytes,
                    uniform_len,
                    opacity,
                    vertex_count,
                } => {
                    let target =
                        layers::batch_target(pass.signature.target, geometry.layers.scope());
                    let registered = self
                        .materials
                        .get(&(material, target))
                        .ok_or(RenderError::MissingMaterial(material))?;
                    revisions
                        .materials
                        .insert((material, target, registered.revision));
                    if registered.extra_layout.is_some()
                        && registered
                            .extra_group
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .is_none()
                    {
                        return Err(RenderError::MissingMaterialBindGroup(material));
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
                        if clip.chain != 0 {
                            return Err(RenderError::ShapedMaterialRequiresShaderClip(material));
                        }
                        let Some(scissor) = material_scissor(clip.rect, scale, pass.pixel_extent)
                        else {
                            continue;
                        };
                        Some(scissor)
                    };
                    let len = uniform_len.min(64);
                    let mut bytes = uniform_bytes;
                    bytes[usize::from(len)..].fill(0);
                    let [a, b, c, d] = bytemuck::cast::<_, [[f32; 4]; 4]>(bytes);
                    let params = [a, b, c, d, [f32::from(len), opacity, 0.0, 0.0]];
                    let key = BatchKey {
                        pipeline: Pipeline::Custom(material.0),
                        scope: geometry.layers.scope(),
                        transform,
                        scissor,
                        vertex_count,
                        barrier: vertex_count != 4 || !registered.batchable,
                    };
                    stats.custom_materials += u32::from(geometry.push(key, bounds, params, clip));
                }
                DrawCmd::PushClip(mut shape) => {
                    if let Some(snap) = snap {
                        shape.bounds = snap.rect(shape.bounds);
                    }
                    geometry.clips.push(clip);
                    clip = geometry.clip_shape(clip, shape, transform);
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
                DrawCmd::PushTransform(local) => {
                    geometry.transform_stack.push(transform);
                    if local != IDENTITY {
                        let world = mul(geometry.transforms[transform], local);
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
                    let world = geometry.transforms[transform];
                    raster = glyph_raster(scale, world, world_space);
                    snap = screen_snap(world);
                }
                DrawCmd::PushLayer {
                    opacity,
                    blend_mode,
                    bounds,
                } => {
                    let hint = geometry.clipped_bounds(Bounds::from_rect(bounds), clip, transform);
                    geometry.push_layer(opacity, blend_mode, hint, surface_clip);
                }
                DrawCmd::PopLayer => {
                    geometry.pop_layer(pass)?;
                }
                _ => return Err(RenderError::UnsupportedDrawCommand),
            }
        }
        if !geometry.clips.is_empty()
            || !geometry.transform_stack.is_empty()
            || geometry.layers.scope() != 0
        {
            return Err(RenderError::UnbalancedDrawList);
        }
        Ok(stats)
    }

    fn texture_flags(
        &self,
        id: TextureId,
        revisions: &mut ResourceRevisions,
    ) -> Result<f32, RenderError> {
        let slot = self
            .textures
            .get(&id)
            .ok_or(RenderError::MissingTexture(id))?;
        revisions.textures.insert((id, slot.revision));
        Ok(slot.flags as f32)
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

    /// Returns a one-based index within the auxiliary tail until the upload is assembled.
    pub(super) fn register_auxiliary(&mut self, record: QuadInstance) -> u32 {
        self.auxiliary.push(record);
        self.auxiliary.len() as u32
    }

    /// Attaches a decoration record to the instance just accepted by `push`.
    fn decorate(&mut self, record: QuadInstance) {
        let slot = self.register_auxiliary(record);
        self.instances.last_mut().expect("accepted quad").meta[1] = slot;
    }

    pub(super) fn append_auxiliary(&mut self) {
        if self.instances.is_empty() || self.auxiliary.is_empty() {
            return;
        }
        let base = self.instances.len() as u32 - 1;
        let rebase = |index: &mut u32| {
            if *index != 0 {
                *index += base;
            }
        };
        for item in &mut self.instances {
            rebase(&mut item.meta[0]);
            rebase(&mut item.meta[1]);
        }
        for record in &mut self.auxiliary {
            rebase(&mut record.meta[0]);
        }
        self.instances.append(&mut self.auxiliary);
    }

    #[inline]
    fn clipped_bounds(&self, local: Bounds, clip: ClipState, transform: usize) -> Option<Bounds> {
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
    fn push(
        &mut self,
        key: BatchKey,
        bounds: Rect,
        params: [[f32; 4]; 5],
        clip: ClipState,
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
        self.push_visible(key, bounds, params, clip, visible);
        true
    }

    #[inline]
    fn push_visible(
        &mut self,
        mut key: BatchKey,
        bounds: Rect,
        params: [[f32; 4]; 5],
        clip: ClipState,
        visible: Bounds,
    ) {
        if self.layers.scope() != 0 {
            key.scope = self.layers.scope();
            self.layers.include(visible);
        }
        self.batcher.push(key, visible);
        let chain = self.materialize_clip(clip.chain);
        self.instances.push(QuadInstance {
            bounds: bytemuck::cast(bounds),
            clip_rect: clip.rect.as_array(),
            params,
            meta: [chain, 0, 0, 0],
        });
    }
}
