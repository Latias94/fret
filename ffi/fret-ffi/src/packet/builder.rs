use std::{fmt, ptr, slice};

use fret_render::{
    Affine2d, BlendMode, ClipContour, ClipShape, DrawCmd, DrawList, FontResolver, PixelSnap, Rect,
};

use crate::{
    abi::{
        FRET_ERR_CAPACITY, FRET_ERR_INVALID_ARGUMENT, FRET_ERR_UNSUPPORTED, FretBytes, FretResult,
    },
    arena::{Allocator, Buffer},
};

use super::{atlas::Atlas, paint::TextRaster, types::*};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Pixels([u32; 4]);

impl Pixels {
    pub fn empty(self) -> bool {
        self.0[2] == 0 || self.0[3] == 0
    }

    pub fn origin(self) -> [u32; 2] {
        [self.0[0], self.0[1]]
    }

    pub fn extent(self) -> [u32; 2] {
        [self.0[2], self.0[3]]
    }

    fn end(self) -> [u32; 2] {
        [self.0[0] + self.0[2], self.0[1] + self.0[3]]
    }

    fn intersection(self, other: Self) -> Self {
        let [x, y] = self.origin();
        let [x2, y2] = self.end();
        let [ox, oy] = other.origin();
        let [ox2, oy2] = other.end();
        let (x, y) = (x.max(ox), y.max(oy));
        Self([
            x,
            y,
            x2.min(ox2).saturating_sub(x),
            y2.min(oy2).saturating_sub(y),
        ])
    }

    fn union(self, other: Self) -> Self {
        if self.empty() || other.empty() {
            return if self.empty() { other } else { self };
        }
        let [x, y] = self.origin();
        let [x2, y2] = self.end();
        let [ox, oy] = other.origin();
        let [ox2, oy2] = other.end();
        let (x, y) = (x.min(ox), y.min(oy));
        Self([x, y, x2.max(ox2) - x, y2.max(oy2) - y])
    }

    pub fn padded(self, pad: u32, extent: [u32; 2]) -> Self {
        let [x, y] = self.origin().map(|start| start.saturating_sub(pad));
        let [x2, y2] = self.end();
        Self([
            x,
            y,
            x2.saturating_add(pad).min(extent[0]) - x,
            y2.saturating_add(pad).min(extent[1]) - y,
        ])
    }

    pub fn logical(self, scale: f32) -> Rect {
        let [x, y, width, height] = self.0.map(|value| value as f32 / scale);
        Rect::new(x, y, width, height)
    }
}

#[derive(Clone, Copy)]
struct Clip {
    head: u32,
    pixels: Pixels,
}

#[derive(Clone, Copy)]
struct Layer {
    target: FretResourceRef,
    depths: [usize; 2],
    hint: Pixels,
    painted: Pixels,
    opacity: f32,
    matrix: u32,
}

/// Reusable storage for a packet. Every successful preparation emits a self-contained frame.
pub struct PacketBuilder {
    pub(super) atlas: Atlas,
    pub(super) text: TextRaster,
    transients: Buffer<FretTransientDesc>,
    passes: Buffer<FretPassDesc>,
    commands: Buffer<FretRenderCmd>,
    instances: Buffer<Word>,
    auxiliary: Buffer<Word>,
    material: Buffer<u8>,
    transforms: Buffer<Affine2d>,
    clips: Buffer<Clip>,
    layers: Buffer<Layer>,
    pub(super) extent: [u32; 2],
    pub(super) scale: f32,
    slot_seen: bool,
}

impl Default for PacketBuilder {
    fn default() -> Self {
        Self::new(Allocator::default())
    }
}

impl fmt::Debug for PacketBuilder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PacketBuilder")
            .finish_non_exhaustive()
    }
}

impl PacketBuilder {
    pub(crate) fn new(allocator: Allocator) -> Self {
        Self {
            atlas: Atlas::new(allocator),
            text: TextRaster::default(),
            transients: Buffer::new(allocator),
            passes: Buffer::new(allocator),
            commands: Buffer::new(allocator),
            instances: Buffer::new(allocator),
            auxiliary: Buffer::new(allocator),
            material: Buffer::new(allocator),
            transforms: Buffer::new(allocator),
            clips: Buffer::new(allocator),
            layers: Buffer::new(allocator),
            extent: [0; 2],
            scale: 1.0,
            slot_seen: false,
        }
    }

    /// Builds a screen-space packet at the supplied logical size and physical pixels per unit.
    /// Any call invalidates the preceding packet. Read the result while this builder is alive and
    /// before calling a mutating method again.
    pub fn prepare(
        &mut self,
        list: &DrawList,
        fonts: &dyn FontResolver,
        viewport: [f32; 2],
        scale: f32,
    ) -> FretResult<FretRenderPacket> {
        self.clear();
        self.extent = viewport_extent(viewport, scale)?;
        self.scale = scale;
        for command in list.commands() {
            self.command(list, fonts, command)?;
        }
        if !(self.layers.is_empty() && self.clips.is_empty() && self.transforms.is_empty()) {
            return Err(FRET_ERR_INVALID_ARGUMENT);
        }
        self.atlas.finish()?;
        let auxiliary =
            FretRange32::new(size_of_val(&*self.instances), size_of_val(&*self.auxiliary))?;
        self.instances.extend_from_slice(&self.auxiliary)?;
        // SAFETY: Words are arrays of initialized u32s with no padding. The byte view borrows
        // the same allocation and is valid for exactly as long as its original slice.
        let ssbo = unsafe {
            slice::from_raw_parts(
                self.instances.as_ptr().cast::<u8>(),
                size_of_val(&*self.instances),
            )
        };
        Ok(FretRenderPacket {
            atlas_ops: slice_ptr(&self.atlas.ops),
            atlas_op_count: self.atlas.ops.len(),
            transients: slice_ptr(&self.transients),
            transient_count: self.transients.len(),
            passes: slice_ptr(&self.passes),
            pass_count: self.passes.len(),
            instance_ssbo: FretBytes::of(ssbo),
            commands: slice_ptr(&self.commands),
            command_count: self.commands.len(),
            atlas_staging: FretBytes::of(&self.atlas.staging),
            material_payloads: FretBytes::of(&self.material),
            auxiliary,
            target_extent: self.extent,
            scale,
            reserved: 0,
        })
    }

    fn clear(&mut self) {
        self.atlas.clear();
        self.transients.clear();
        self.passes.clear();
        self.commands.clear();
        self.instances.clear();
        self.auxiliary.clear();
        self.material.clear();
        self.transforms.clear();
        self.clips.clear();
        self.layers.clear();
        self.slot_seen = false;
    }

    fn command(
        &mut self,
        list: &DrawList,
        fonts: &dyn FontResolver,
        command: &DrawCmd,
    ) -> FretResult<()> {
        match *command {
            DrawCmd::SdfQuad {
                bounds,
                fill,
                border_width,
                paint,
                opacity,
            } => self.quad(list, bounds, fill, border_width, paint, opacity),
            DrawCmd::Sprite {
                bounds,
                texture,
                uv,
                tint,
                paint,
            }
            | DrawCmd::ExternalTexture {
                bounds,
                texture,
                uv,
                tint,
                paint,
            } => {
                let sprite = matches!(command, DrawCmd::Sprite { .. });
                self.texture(list, bounds, texture, uv, tint, paint, sprite)
            }
            DrawCmd::GlyphRun {
                source,
                color,
                offset,
                stroke_width,
                tint_color_glyphs,
            } => self.glyph_run(
                list,
                fonts,
                source,
                color,
                offset,
                stroke_width,
                tint_color_glyphs,
            ),
            DrawCmd::PushClip(shape) => self.push_clip(list, shape),
            DrawCmd::PopClip => {
                if self.clips.len() <= self.layers.last().map_or(0, |layer| layer.depths[0]) {
                    return Err(FRET_ERR_INVALID_ARGUMENT);
                }
                self.clips.truncate(self.clips.len() - 1);
                Ok(())
            }
            DrawCmd::PushTransform(id) => {
                let local =
                    screen_transform(*list.transform(id).ok_or(FRET_ERR_INVALID_ARGUMENT)?)?;
                let world = self.transform().compose(local);
                finite(world.to_cols_array())?;
                self.transforms.push(world)
            }
            DrawCmd::PopTransform => {
                if self.transforms.len() <= self.layers.last().map_or(0, |layer| layer.depths[1]) {
                    return Err(FRET_ERR_INVALID_ARGUMENT);
                }
                self.transforms.truncate(self.transforms.len() - 1);
                Ok(())
            }
            DrawCmd::PushLayer {
                opacity,
                blend_mode,
                bounds,
                color_matrix,
            } => {
                if blend_mode != BlendMode::SrcOver {
                    return Err(FRET_ERR_UNSUPPORTED);
                }
                let matrix = color_matrix
                    .map(|id| list.color_matrix(id).ok_or(FRET_ERR_INVALID_ARGUMENT))
                    .transpose()?;
                let matrix = if let Some(matrix) =
                    matrix.filter(|matrix| **matrix != fret_render::ColorMatrix::IDENTITY)
                {
                    let mut record = [[0; 4]; 5];
                    for (i, row) in matrix.rows.into_iter().enumerate() {
                        let [r, g, b, a, bias] = finite(row)?;
                        record[i] = [r, g, b, a].map(f32::to_bits);
                        record[4][i] = bias.to_bits();
                    }
                    self.add_aux(&record)?
                } else {
                    FRET_NO_AUX
                };
                self.push_layer(bounds, opacity, matrix)
            }
            DrawCmd::PopLayer => self.pop_layer(),
            DrawCmd::BackdropBlur {
                bounds,
                corners,
                radius,
                opacity,
                saturation,
            } => self.backdrop(bounds, corners, radius, opacity, saturation),
            DrawCmd::CustomMaterial {
                bounds,
                material,
                payload,
                opacity,
                vertex_count,
            } => {
                let payload = list
                    .material_payload(payload)
                    .ok_or(FRET_ERR_INVALID_ARGUMENT)?;
                let mut instance = self.local_instance(bounds, FRET_INSTANCE_CUSTOM_MATERIAL)?;
                instance.params[0] = unit_opacity(opacity);
                let scissor = self.visible(bounds, 0)?;
                if scissor.empty() || vertex_count == 0 {
                    return Ok(());
                }
                let range = FretRange32::new(self.material.len(), payload.len())?;
                self.material.extend_from_slice(payload)?;
                self.draw(
                    self.target(),
                    instance,
                    scissor,
                    FretRenderCmd {
                        kind: FRET_CMD_CUSTOM_MATERIAL,
                        id: material.0,
                        vertex_count,
                        payload: range,
                        ..FretRenderCmd::default()
                    },
                )
            }
            DrawCmd::RenderSlot { id, bounds } => {
                if !self.layers.is_empty() {
                    return Err(FRET_ERR_UNSUPPORTED);
                }
                let scissor = self.visible(bounds, 0)?;
                if scissor.empty() {
                    return Ok(());
                }
                self.slot_seen = true;
                let instance = self.local_instance(bounds, FRET_INSTANCE_HOST_RENDER_SLOT)?;
                self.draw(
                    FretResourceRef::TARGET,
                    instance,
                    scissor,
                    FretRenderCmd {
                        kind: FRET_CMD_HOST_RENDER_SLOT,
                        id,
                        ..FretRenderCmd::default()
                    },
                )
            }
            _ => Err(FRET_ERR_UNSUPPORTED),
        }
    }

    pub(super) fn transform(&self) -> Affine2d {
        self.transforms
            .last()
            .copied()
            .unwrap_or(Affine2d::IDENTITY)
    }

    pub(super) fn snap(&self) -> Option<PixelSnap> {
        PixelSnap::new(self.scale, self.transform())
    }

    fn clip(&self) -> Clip {
        self.clips.last().copied().unwrap_or_else(|| Clip {
            head: FRET_NO_AUX,
            pixels: self.full_target(),
        })
    }

    pub(super) fn clip_is_empty(&self) -> bool {
        self.clip().pixels.empty()
    }

    fn full_target(&self) -> Pixels {
        Pixels([0, 0, self.extent[0], self.extent[1]])
    }

    fn cover(&self, bounds: Rect, pad: u32) -> FretResult<Pixels> {
        rect_array(bounds)?;
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return Ok(Pixels::default());
        }
        let scale = f64::from(self.scale);
        let pad = f64::from(pad);
        let [x, y, width, height] =
            [bounds.x, bounds.y, bounds.width, bounds.height].map(f64::from);
        let extent = self.extent.map(f64::from);
        let left = (x * scale - pad).floor().clamp(0.0, extent[0]) as u32;
        let top = (y * scale - pad).floor().clamp(0.0, extent[1]) as u32;
        let right = ((x + width) * scale + pad).ceil().clamp(0.0, extent[0]) as u32;
        let bottom = ((y + height) * scale + pad).ceil().clamp(0.0, extent[1]) as u32;
        Ok(Pixels([left, top, right - left, bottom - top]))
    }

    pub(super) fn visible(&self, bounds: Rect, pad: u32) -> FretResult<Pixels> {
        Ok(self
            .visible_on_surface(bounds, pad)?
            .intersection(self.clip().pixels))
    }

    pub(super) fn visible_on_surface(&self, bounds: Rect, pad: u32) -> FretResult<Pixels> {
        rect_array(bounds)?;
        let transform = self.transform();
        if bounds.width <= 0.0 || bounds.height <= 0.0 || transform.inverse(0.0).is_none() {
            return Ok(Pixels::default());
        }
        self.cover(transform.bounds(bounds), pad)
    }

    fn push_clip(&mut self, list: &DrawList, shape: ClipShape) -> FretResult<()> {
        let Clip { mut head, pixels } = self.clip();
        let contour = list
            .resolve_clip(shape, self.snap())
            .ok_or(FRET_ERR_INVALID_ARGUMENT)?;
        let transform = self.transform();
        if pixels.empty() || contour.is_empty() || transform.inverse(0.0).is_none() {
            return self.clips.push(Clip {
                head,
                pixels: Pixels::default(),
            });
        }
        let coarse = self.cover(contour.coarse_bounds(transform), 1)?;
        if let Some(outer) = contour.outer_boundary() {
            head = self.clip_record(outer, transform, head)?;
        }
        let head = self.clip_record(contour, transform, head)?;
        self.clips.push(Clip {
            head,
            pixels: pixels.intersection(coarse),
        })
    }

    fn clip_record(
        &mut self,
        contour: ClipContour<'_>,
        transform: Affine2d,
        parent: u32,
    ) -> FretResult<u32> {
        let [a, b, c, d, x, y] = transform
            .inverse(0.0)
            .ok_or(FRET_ERR_INVALID_ARGUMENT)?
            .to_cols_array();
        let [clip_x, clip_y] = contour.axes.map(u32::from);
        let planes = contour
            .polygon()
            .map_or(&[][..], |polygon| polygon.planes());
        let head = self.add_aux(&[
            [a, c, x, 0.0].map(f32::to_bits),
            [b, d, y, 0.0].map(f32::to_bits),
            rect_array(contour.bounds)?.map(f32::to_bits),
            contour.radii.map(f32::to_bits),
            [
                parent,
                clip_x | (clip_y << 1) | (u32::from(contour.is_elliptical()) << 2),
                contour.insets[0],
                contour.insets[1],
            ],
            [planes.len() as u32, 0, 0, 0],
        ])?;
        for &[nx, ny, bias] in planes {
            self.add_aux(&[[nx, ny, bias, 0.0].map(f32::to_bits)])?;
        }
        Ok(head)
    }

    pub(super) fn add_aux(&mut self, words: &[Word]) -> FretResult<u32> {
        let first = FretRange32::new(self.auxiliary.len(), words.len())?.start;
        self.auxiliary.extend_from_slice(words)?;
        Ok(first)
    }

    pub(super) fn local_instance(&self, bounds: Rect, kind: u32) -> FretResult<FretGpuInstance> {
        let mut instance = screen_instance(bounds, kind)?;
        let [a, b, c, d, x, y] = self.transform().to_cols_array();
        instance.transform_x = [a, c, x, 0.0];
        instance.transform_y = [b, d, y, 0.0];
        instance.refs[1] = self.clip().head;
        Ok(instance)
    }

    pub(super) fn aa_pad(&self) -> [f32; 2] {
        self.transform().inverse(0.0).map_or([0.0; 2], |inverse| {
            let [a, b, c, d, _, _] = inverse.to_cols_array();
            [a.abs() + c.abs(), b.abs() + d.abs()].map(|value| value / self.scale)
        })
    }

    pub(super) fn target(&self) -> FretResourceRef {
        self.layers
            .last()
            .map_or(FretResourceRef::TARGET, |layer| layer.target)
    }

    fn push_layer(&mut self, bounds: Rect, opacity: f32, matrix: u32) -> FretResult<()> {
        let hint = self.visible(bounds, 0)?;
        let target = self.transient(FRET_FORMAT_RGBA16_FLOAT, self.full_target())?;
        self.graphics(target)?;
        self.layers.push(Layer {
            target,
            depths: [self.clips.len(), self.transforms.len()],
            hint,
            painted: Pixels::default(),
            opacity: unit_opacity(opacity),
            matrix,
        })
    }

    fn pop_layer(&mut self) -> FretResult<()> {
        let layer = *self.layers.last().ok_or(FRET_ERR_INVALID_ARGUMENT)?;
        if layer.depths != [self.clips.len(), self.transforms.len()] {
            return Err(FRET_ERR_INVALID_ARGUMENT);
        }
        self.layers.truncate(self.layers.len() - 1);
        let crop = if layer.painted.empty() || layer.opacity == 0.0 {
            Pixels([0, 0, 1, 1])
        } else {
            layer.painted.union(layer.hint)
        };
        let desc = &mut self.transients[layer.target.id as usize];
        desc.origin = crop.origin();
        desc.extent = crop.extent();
        if layer.painted.empty() || layer.opacity == 0.0 {
            return Ok(());
        }
        let mut instance = screen_instance(crop.logical(self.scale), FRET_INSTANCE_LAYER)?;
        instance.color = [1.0, 1.0, 1.0, layer.opacity];
        instance.refs[1] = self.clip().head;
        instance.refs[2] = layer.matrix;
        self.draw(
            self.target(),
            instance,
            crop,
            FretRenderCmd {
                kind: FRET_CMD_DRAW,
                source: layer.target,
                vertex_count: 4,
                ..FretRenderCmd::default()
            },
        )
    }

    pub(super) fn can_capture_root(&self) -> bool {
        self.layers.is_empty() && !self.slot_seen
    }

    pub(super) fn transient(&mut self, format: u32, pixels: Pixels) -> FretResult<FretResourceRef> {
        let id = FretRange32::new(self.transients.len(), 1)?.start;
        self.transients.push(FretTransientDesc {
            format,
            origin: pixels.origin(),
            extent: pixels.extent(),
            first_pass_idx: u32::MAX,
            ..FretTransientDesc::default()
        })?;
        Ok(FretResourceRef {
            kind: FRET_RESOURCE_TRANSIENT,
            id,
        })
    }

    fn use_texture(&mut self, resource: FretResourceRef, pass: u32, usage: u32) {
        if resource.kind == FRET_RESOURCE_TRANSIENT {
            let entry = &mut self.transients[resource.id as usize];
            entry.first_pass_idx = entry.first_pass_idx.min(pass);
            entry.last_pass_idx = pass;
            entry.usage |= usage;
        }
    }

    fn graphics(&mut self, target: FretResourceRef) -> FretResult<u32> {
        if self
            .passes
            .last()
            .is_some_and(|pass| pass.kind == FRET_PASS_GRAPHICS && pass.target == target)
        {
            return Ok((self.passes.len() - 1) as u32);
        }
        let pass = FretRange32::new(self.passes.len(), 1)?.start;
        let clear = target.kind == FRET_RESOURCE_TRANSIENT
            && self.transients[target.id as usize].usage == 0;
        self.passes.push(FretPassDesc {
            kind: FRET_PASS_GRAPHICS,
            load: if clear {
                FRET_CLEAR_TRANSPARENT
            } else {
                FRET_LOAD
            },
            target,
            commands: FretRange32::new(self.commands.len(), 0)?,
            ..FretPassDesc::default()
        })?;
        self.use_texture(target, pass, FRET_USAGE_ATTACHMENT);
        Ok(pass)
    }

    pub(super) fn copy_root(
        &mut self,
        source_rect: Pixels,
        target: FretResourceRef,
    ) -> FretResult<()> {
        let pass = FretRange32::new(self.passes.len(), 1)?.start;
        self.passes.push(FretPassDesc {
            kind: FRET_PASS_COPY_RECT,
            target,
            copy_source: FretResourceRef::TARGET,
            copy_source_origin: source_rect.origin(),
            copy_extent: source_rect.extent(),
            ..FretPassDesc::default()
        })?;
        self.use_texture(target, pass, FRET_USAGE_COPY_DST);
        Ok(())
    }

    pub(super) fn draw(
        &mut self,
        target: FretResourceRef,
        instance: FretGpuInstance,
        scissor: Pixels,
        mut command: FretRenderCmd,
    ) -> FretResult<()> {
        let pass = self.graphics(target)?;
        self.use_texture(command.source, pass, FRET_USAGE_SAMPLED);
        self.use_texture(command.secondary_source, pass, FRET_USAGE_SAMPLED);
        let index = self.instances.len() / FRET_INSTANCE_WORDS as usize;
        command.instances = FretRange32::new(index, 1)?;
        command.scissor = scissor.0;
        self.instances.extend_from_slice(&instance.words())?;
        if let Some(layer) = self
            .layers
            .last_mut()
            .filter(|layer| layer.target == target)
        {
            layer.painted = layer.painted.union(scissor);
        }

        let commands = &mut self.passes[pass as usize].commands;
        if commands.count > 0 && command.kind == FRET_CMD_DRAW {
            let last = &mut self.commands[commands.start as usize + commands.count as usize - 1];
            if last.kind == FRET_CMD_DRAW
                && last.source == command.source
                && last.secondary_source == command.secondary_source
            {
                last.instances.count += 1;
                last.scissor = Pixels(last.scissor).union(scissor).0;
                return Ok(());
            }
        }
        FretRange32::new(self.commands.len(), 1)?;
        self.commands.push(command)?;
        commands.count += 1;
        Ok(())
    }
}

pub(super) fn screen_instance(bounds: Rect, kind: u32) -> FretResult<FretGpuInstance> {
    Ok(FretGpuInstance {
        bounds: rect_array(bounds)?,
        uv: [0.0, 0.0, 1.0, 1.0],
        transform_x: [1.0, 0.0, 0.0, 0.0],
        transform_y: [0.0, 1.0, 0.0, 0.0],
        refs: [kind, FRET_NO_AUX, FRET_NO_AUX, 0],
        ..FretGpuInstance::default()
    })
}

pub(super) fn rect_array(bounds: Rect) -> FretResult<[f32; 4]> {
    finite([bounds.x, bounds.y, bounds.width, bounds.height])
}

pub(super) fn finite<const N: usize>(values: [f32; N]) -> FretResult<[f32; N]> {
    values
        .into_iter()
        .all(f32::is_finite)
        .then_some(values)
        .ok_or(FRET_ERR_INVALID_ARGUMENT)
}

pub(super) fn unit_opacity(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

fn viewport_extent(viewport: [f32; 2], scale: f32) -> FretResult<[u32; 2]> {
    if !scale.is_finite() || scale <= 0.0 || !viewport.into_iter().all(|v| v.is_finite() && v > 0.0)
    {
        return Err(FRET_ERR_INVALID_ARGUMENT);
    }
    let extent = viewport.map(|v| (f64::from(v) * f64::from(scale)).ceil());
    if extent.into_iter().any(|edge| edge > f64::from(u32::MAX)) {
        return Err(FRET_ERR_CAPACITY);
    }
    // Inverse mapping is used for cropped attachments and antialiasing.
    finite(extent.map(|edge| edge as f32 / scale))?;
    Ok(extent.map(|edge| edge as u32))
}

fn screen_transform([x, y, z, t]: [[f32; 4]; 4]) -> FretResult<Affine2d> {
    if x[2..] != [0.0, 0.0]
        || y[2..] != [0.0, 0.0]
        || z != [0.0, 0.0, 1.0, 0.0]
        || t[2..] != [0.0, 1.0]
    {
        return Err(FRET_ERR_UNSUPPORTED);
    }
    Ok(Affine2d::from_cols(
        [x[0], x[1]],
        [y[0], y[1]],
        [t[0], t[1]],
    ))
}

fn slice_ptr<T>(values: &[T]) -> *const T {
    if values.is_empty() {
        ptr::null()
    } else {
        values.as_ptr()
    }
}
