//! Fence-protected dynamic uniform ranges. Recorded passes keep prior buffers alive across growth.

use std::{num::NonZeroU64, sync::Arc};

use super::{FrameBuffers, Matrix, RenderError};
use bytemuck::{Pod, Zeroable};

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
}

#[derive(Debug, Default)]
pub(super) struct Uniforms {
    buffer: Option<wgpu::Buffer>,
    binding: Option<wgpu::BindGroup>,
    slots: Vec<Slot>,
    scratch: Vec<u8>,
    transforms: Vec<Matrix>,
}

#[derive(Debug)]
struct Slot {
    start: u64,
    end: u64,
    globals: Option<Globals>,
    pin: Arc<()>,
}

pub(super) struct UniformRange {
    pub binding: wgpu::BindGroup,
    pub pin: Arc<()>,
    start: u32,
    stride: u32,
}

impl UniformRange {
    pub fn offset(&self, transform: usize) -> u32 {
        self.start + self.stride * transform as u32
    }
}

impl Uniforms {
    pub fn update_geometry(&mut self, transforms: &[Matrix], storage_grew: bool) {
        if self.transforms != transforms {
            self.transforms.clear();
            self.transforms.extend_from_slice(transforms);
            for slot in &mut self.slots {
                slot.globals = None;
            }
        }
        if storage_grew {
            self.binding = None;
        }
    }

    pub fn acquire(
        &mut self,
        (device, queue): (&wgpu::Device, &wgpu::Queue),
        (layout, buffers): (&wgpu::BindGroupLayout, &FrameBuffers),
        globals: Globals,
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
                self.buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Fret dynamic uniform ring"),
                    size,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
                self.binding = None;
                self.slots.clear();
                start = 0;
            }
            let end = start + bytes;
            let buffer = self.buffer.as_ref().expect("allocated uniform ring");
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
            queue.write_buffer(buffer, start, &self.scratch);
            self.slots
                .retain(|slot| slot.end <= start || slot.start >= end);
            let index = self.slots.partition_point(|slot| slot.start < start);
            self.slots.insert(
                index,
                Slot {
                    start,
                    end,
                    globals: Some(globals),
                    pin: Arc::new(()),
                },
            );
            &self.slots[index]
        };
        let buffer = self.buffer.as_ref().expect("allocated uniform ring");
        let binding = self
            .binding
            .get_or_insert_with(|| buffers.bind_group(device, layout, buffer));
        Ok(UniformRange {
            binding: binding.clone(),
            pin: Arc::clone(&slot.pin),
            start: slot.start as u32,
            stride: stride as u32,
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

pub(super) fn binding_size() -> NonZeroU64 {
    NonZeroU64::new(size_of::<Globals>() as u64).expect("nonempty globals")
}
