//! Fence-protected dynamic uniform ranges. Recorded passes keep prior buffers alive across growth.

use std::{num::NonZeroU64, sync::Arc};

use super::{FrameBuffers, Matrix, RenderError};
use bytemuck::{Pod, Zeroable};
use fret_render::capacity::{CapacityWindow, trim_target};

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(super) struct Globals {
    pub view_proj: Matrix,
    pub local_transform: Matrix,
    pub viewport_size: [f32; 2],
    pub attachment_size: [f32; 2],
    pub scale_factor: f32,
    pub hdr_white_scale: f32,
    pub flags: u32,
    pub primitive_aux_start: u32,
    pub gamma_ratios: [f32; 4],
    pub glyph_contrast: f32,
    pub reserved: [u32; 3],
}

impl Globals {
    pub fn encode_flags(
        software_srgb: bool,
        glyph_display_srgb: bool,
        world_glyphs: bool,
        tune_glyphs: bool,
        exact_glyph_grid: bool,
    ) -> u32 {
        // Bits 0–4 select software sRGB, display-weight compensation, world filtering,
        // calibrated glyph coverage, and a 1:1 physical viewport, respectively.
        u32::from(software_srgb)
            | (u32::from(glyph_display_srgb) << 1)
            | (u32::from(world_glyphs) << 2)
            | (u32::from(tune_glyphs) << 3)
            | (u32::from(exact_glyph_grid) << 4)
    }

    pub fn dither_flags(format: wgpu::TextureFormat) -> u32 {
        use wgpu::TextureFormat::{Bgra8Unorm, Bgra8UnormSrgb, Rgba8Unorm, Rgba8UnormSrgb};
        match format {
            Rgba8Unorm | Bgra8Unorm => 1 << 5,
            Rgba8UnormSrgb | Bgra8UnormSrgb => (1 << 5) | (1 << 6),
            _ => 0,
        }
    }

    pub fn headroom_flags(headroom: Option<f32>) -> u32 {
        headroom.map_or(0, |value| value.to_bits() & 0xffff_ff00)
    }
}

#[derive(Debug, Default)]
pub(super) struct Uniforms {
    buffer: Option<wgpu::Buffer>,
    binding: Option<wgpu::BindGroup>,
    slots: Vec<Slot>,
    views: Vec<StagedView>,
    extra_view: Option<StagedView>,
    scratch: Vec<u8>,
    transforms: Vec<Matrix>,
    capacity: CapacityWindow<3>,
    frame_bytes: usize,
    frame_end: usize,
}

#[derive(Debug)]
struct Slot {
    start: u64,
    end: u64,
    globals: Option<Globals>,
    pin: Arc<()>,
}

#[derive(Debug, Clone)]
pub(super) struct UniformRange {
    pub binding: wgpu::BindGroup,
    pub pin: Arc<()>,
    start: u32,
    stride: u32,
    end: u64,
    bytes: u64,
}

#[derive(Debug)]
struct StagedView {
    globals: Globals,
    range: UniformRange,
    selected: bool,
    pending: bool,
}

impl UniformRange {
    pub fn offset(&self, transform: usize) -> u32 {
        self.start + self.stride * transform as u32
    }
}

impl Uniforms {
    pub fn update_geometry(&mut self, transforms: &[Matrix], storage_resized: bool) {
        if self.transforms != transforms {
            self.views.clear();
            self.extra_view = None;
            self.transforms.clear();
            self.transforms.extend_from_slice(transforms);
            for slot in &mut self.slots {
                slot.globals = None;
            }
        }
        if storage_resized {
            self.views.clear();
            self.extra_view = None;
            self.binding = None;
        }
    }

    pub fn begin_views(&mut self) {
        self.extra_view = None;
        for view in &mut self.views {
            view.selected = false;
        }
    }

    pub fn finish_views(&mut self) {
        self.views.retain(|view| view.selected);
    }

    pub fn submit_views(&mut self) {
        for view in self.views.iter_mut().chain(self.extra_view.iter_mut()) {
            view.pending = false;
        }
    }

    pub fn discard_pending_views(&mut self) {
        self.views.retain(|view| !view.pending);
        self.extra_view.take_if(|view| view.pending);
    }

    pub fn ready_view(&self, globals: Globals) -> Result<UniformRange, RenderError> {
        self.views
            .iter()
            .chain(self.extra_view.iter())
            .find(|view| !view.pending && view.globals == globals)
            .map(|view| view.range.clone())
            .ok_or(RenderError::RingUploadRequired)
    }

    pub fn stage_extra_view(
        &mut self,
        device: &wgpu::Device,
        bindings: (&wgpu::BindGroupLayout, &FrameBuffers),
        globals: Globals,
        upload: &mut impl FnMut(&wgpu::Buffer, u64, &[u8]) -> Result<(), RenderError>,
    ) -> Result<(), RenderError> {
        if let Some(view) = self
            .views
            .iter()
            .chain(self.extra_view.iter())
            .find(|view| view.globals == globals)
        {
            self.frame_end = self.frame_end.max(view.range.end as usize);
            self.frame_bytes = self.frame_bytes.max(view.range.bytes as usize);
            return Ok(());
        }
        self.extra_view = None;
        let range = self.acquire_with(device, bindings, globals, false, upload)?;
        self.extra_view = Some(StagedView {
            globals,
            range,
            selected: false,
            pending: true,
        });
        Ok(())
    }

    pub fn stage_view(
        &mut self,
        device: &wgpu::Device,
        bindings: (&wgpu::BindGroupLayout, &FrameBuffers),
        globals: Globals,
        upload: &mut impl FnMut(&wgpu::Buffer, u64, &[u8]) -> Result<(), RenderError>,
    ) -> Result<(), RenderError> {
        if let Some(view) = self.views.iter_mut().find(|view| view.globals == globals) {
            view.selected = true;
            self.frame_end = self.frame_end.max(view.range.end as usize);
            self.frame_bytes = self.frame_bytes.max(view.range.bytes as usize);
        } else {
            let range = self.acquire_with(device, bindings, globals, false, upload)?;
            self.views.push(StagedView {
                globals,
                range,
                selected: true,
                pending: true,
            });
        }
        Ok(())
    }

    pub fn observe_prepare(&mut self, device: &wgpu::Device) {
        let Some([transforms, scratch, extent]) = self.capacity.observe([
            self.transforms.len(),
            std::mem::take(&mut self.frame_bytes),
            std::mem::take(&mut self.frame_end),
        ]) else {
            return;
        };
        if let Some(target) = trim_target(self.transforms.capacity(), transforms) {
            self.transforms.shrink_to(target);
        }
        if let Some(target) = trim_target(self.scratch.capacity(), scratch) {
            self.scratch.truncate(scratch);
            self.scratch.shrink_to(target);
        }
        let current = self.buffer.as_ref().map_or(0, wgpu::Buffer::size);
        if let Some(target) = trim_target(current as usize, extent) {
            let size = (target as u64)
                .next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT)
                .min(current);
            // Recorded passes retain their bindings even if this ring starts a new buffer.
            self.buffer = (size != 0).then(|| uniform_buffer(device, size));
            self.binding = None;
            self.views.clear();
            self.extra_view = None;
            self.slots.clear();
            self.slots.shrink_to(4);
        }
    }

    pub fn acquire(
        &mut self,
        (device, queue): (&wgpu::Device, &wgpu::Queue),
        (layout, buffers): (&wgpu::BindGroupLayout, &FrameBuffers),
        globals: Globals,
    ) -> Result<UniformRange, RenderError> {
        self.acquire_with(
            device,
            (layout, buffers),
            globals,
            true,
            |buffer, offset, bytes| {
                queue.write_buffer(buffer, offset, bytes);
                Ok(())
            },
        )
    }

    fn acquire_with(
        &mut self,
        device: &wgpu::Device,
        (layout, buffers): (&wgpu::BindGroupLayout, &FrameBuffers),
        globals: Globals,
        publish: bool,
        mut upload: impl FnMut(&wgpu::Buffer, u64, &[u8]) -> Result<(), RenderError>,
    ) -> Result<UniformRange, RenderError> {
        let limits = device.limits();
        let alignment = u64::from(limits.min_uniform_buffer_offset_alignment).max(1);
        let stride = (size_of::<Globals>() as u64).div_ceil(alignment) * alignment;
        let bytes = stride * self.transforms.len() as u64;
        let limit = limits
            .max_buffer_size
            .min(u64::from(u32::MAX) + 1)
            .min(usize::MAX as u64);
        if bytes > limit {
            return Err(RenderError::UniformBufferFull);
        }
        let slot = if let Some(slot) = self.slots.iter().find(|slot| slot.globals == Some(globals))
        {
            slot
        } else {
            let current = self.buffer.as_ref().map_or(0, wgpu::Buffer::size);
            let mut start = self.free_start(bytes);
            if start + bytes > current {
                // Grow while earlier draws keep their old binding. If the device limit is
                // reached, replace the full buffer and reuse its capacity from the beginning.
                let size = (start + bytes).next_power_of_two().min(limit).max(current);
                self.buffer = Some(uniform_buffer(device, size));
                self.binding = None;
                self.slots.clear();
                start = 0;
            }
            let end = start + bytes;
            let buffer = self.buffer.as_ref().ok_or(RenderError::UniformBufferFull)?;
            self.scratch.resize(bytes as usize, 0);
            let mut data = globals;
            for (record, &transform) in self
                .scratch
                .chunks_exact_mut(stride as usize)
                .zip(&self.transforms)
            {
                data.local_transform = transform;
                record[..size_of::<Globals>()].copy_from_slice(bytemuck::bytes_of(&data));
            }
            upload(buffer, start, &self.scratch)?;
            let index = self.slots.partition_point(|slot| slot.end <= start);
            let end_index = self.slots.partition_point(|slot| slot.start < end);
            let pin = self
                .slots
                .drain(index..end_index)
                .next()
                .map(|slot| slot.pin)
                .unwrap_or_default();
            self.slots.insert(
                index,
                Slot {
                    start,
                    end,
                    globals: publish.then_some(globals),
                    pin,
                },
            );
            &self.slots[index]
        };
        let buffer = self.buffer.as_ref().ok_or(RenderError::UniformBufferFull)?;
        let binding = self
            .binding
            .get_or_insert_with(|| buffers.bind_group(device, layout, buffer));
        self.frame_bytes = self.frame_bytes.max(bytes as usize);
        self.frame_end = self.frame_end.max(slot.end as usize);
        Ok(UniformRange {
            binding: binding.clone(),
            pin: Arc::clone(&slot.pin),
            start: slot.start as u32,
            stride: stride as u32,
            end: slot.end,
            bytes,
        })
    }

    fn free_start(&self, bytes: u64) -> u64 {
        let mut start = 0;
        for slot in &self.slots {
            if Arc::strong_count(&slot.pin) == 1 {
                continue;
            }
            if start + bytes <= slot.start {
                break;
            }
            start = slot.end;
        }
        start
    }
}

fn uniform_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Fret dynamic uniform ring"),
        size,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

pub(super) fn binding_size() -> NonZeroU64 {
    NonZeroU64::new(size_of::<Globals>() as u64).expect("nonempty globals")
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn a_thousand_staged_projections_reuse_uniform_buffers_after_their_draws_complete() {
    use crate::{
        FrameRingUpload, PassTargetKey, StagingRing, UiRenderPass, WgpuUiRenderer, ortho_projection,
    };
    use fret_render::{Color, DrawList, Rect, UiSurface, font_resolver};

    let instance = wgpu::Instance::default();
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
        return;
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut ring = StagingRing::new(&device);
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let extent = [16, 16];
    let viewport = [0.0, 0.0, 16.0, 16.0, 0.0, 1.0];
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: extent[0],
            height: extent[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut list = DrawList::new();
    list.push_quad(
        Rect::new(2.0, 2.0, 8.0, 8.0),
        Color::WHITE,
        Default::default(),
        1.0,
        Default::default(),
    );
    let mut encoder = device.create_command_encoder(&Default::default());
    ring.begin_frame().unwrap();
    let token = renderer
        .prepare_with_ring(
            &mut state,
            &list,
            PassTargetKey::new(format),
            UiSurface::Offscreen {
                width: 16.0,
                height: 16.0,
                scale_factor: 1.0,
            },
            &font_resolver(|_| None),
            FrameRingUpload {
                encoder: &mut encoder,
                ring: &mut ring,
            },
        )
        .unwrap();
    ring.finish(&mut encoder).unwrap();
    queue.submit([encoder.finish()]);
    token.confirm_submitted();
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let baseline = device.get_internal_counters().hal.buffers.read();
    assert!(baseline > 0);
    for frame in 0..1_001 {
        let mut projection = ortho_projection(16.0, 16.0);
        projection[3][0] += (frame + 1) as f32 / 2048.0;
        let mut upload = device.create_command_encoder(&Default::default());
        ring.begin_frame().unwrap();
        let token = renderer
            .stage_view_with_ring(
                &mut state,
                (extent, viewport),
                Some(projection),
                FrameRingUpload {
                    encoder: &mut upload,
                    ring: &mut ring,
                },
            )
            .unwrap();
        ring.finish(&mut upload).unwrap();
        queue.submit([upload.finish()]);
        token.confirm_submitted();
        let mut draw = device.create_command_encoder(&Default::default());
        {
            let mut pass = draw.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            renderer
                .render_with_projection(
                    &state,
                    &mut UiRenderPass::new(&mut pass, extent),
                    projection,
                )
                .unwrap();
        }
        queue.submit([draw.finish()]);
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let uniforms = state.uniforms.get_mut().unwrap();
        assert_eq!(uniforms.views.len(), 1);
        assert!(uniforms.extra_view.is_some());
        assert!(uniforms.slots.len() <= 2);
        assert!(device.get_internal_counters().hal.buffers.read() <= baseline + 1);
        assert_eq!(ring.resident_chunks(), 1);
    }
}
