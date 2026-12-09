//! Per-surface GPU residency for the indexed paint tables.

use fret_render::{GpuBgImagePayload, GpuGradientPayload, PaintPayloadBuffer};

use super::{RenderError, TextureSamplerDesc, WgpuUiRenderer, resources::storage_buffer};

#[derive(Debug, Clone, Copy)]
pub(super) enum IndexedPaint {
    Gradient,
    BgImage,
}

impl IndexedPaint {
    const ALL: [Self; 2] = [Self::Gradient, Self::BgImage];

    pub(super) fn group(self) -> u32 {
        match self {
            Self::Gradient => 1,
            Self::BgImage => 2,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Gradient => "Fret indexed gradient",
            Self::BgImage => "Fret indexed background image",
        }
    }

    fn row_size(self) -> u64 {
        match self {
            Self::Gradient => size_of::<GpuGradientPayload>() as u64,
            Self::BgImage => size_of::<GpuBgImagePayload>() as u64,
        }
    }
}

#[derive(Debug)]
pub(super) struct PaintLayout {
    binding: wgpu::BindGroupLayout,
    pub(super) pipeline: wgpu::PipelineLayout,
    samplers: Option<[wgpu::Sampler; 2]>,
}

impl PaintLayout {
    pub(super) fn new(renderer: &WgpuUiRenderer, kind: IndexedPaint) -> Self {
        let device = &renderer.device;
        let label = Some(kind.label());
        let sampler = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let entries = [
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(kind.row_size()),
                },
                count: None,
            },
            sampler(1),
            sampler(2),
        ];
        let sampler_count = if matches!(kind, IndexedPaint::BgImage) {
            2
        } else {
            0
        };
        let binding = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label,
            entries: &entries[..1 + sampler_count],
        });
        let quad_bindings = [Some(&renderer.frame_layout), Some(&binding)];
        let image_bindings = [
            Some(&renderer.frame_layout),
            Some(&renderer.textures_layout),
            Some(&binding),
        ];
        let pipeline = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label,
            bind_group_layouts: match kind {
                IndexedPaint::Gradient => &quad_bindings,
                IndexedPaint::BgImage => &image_bindings,
            },
            immediate_size: 0,
        });
        let samplers = matches!(kind, IndexedPaint::BgImage).then(|| {
            [
                renderer.samplers[&TextureSamplerDesc::LINEAR].clone(),
                TextureSamplerDesc::default().create(device),
            ]
        });
        Self {
            binding,
            pipeline,
            samplers,
        }
    }

    fn create_buffer(
        &self,
        device: &wgpu::Device,
        kind: IndexedPaint,
        capacity: u64,
    ) -> PaintBuffer {
        let buffer = storage_buffer(device, capacity, kind.label());
        let storage = wgpu::BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        };
        let create_binding = |entries: &[wgpu::BindGroupEntry<'_>]| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(kind.label()),
                layout: &self.binding,
                entries,
            })
        };
        let binding = if let Some([linear, nearest]) = &self.samplers {
            create_binding(&[
                storage,
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(linear),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(nearest),
                },
            ])
        } else {
            create_binding(&[storage])
        };
        PaintBuffer {
            buffer,
            binding,
            owner: None,
            uploaded: [None; 2],
            shadow: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowStamp {
    id: u64,
    revision: u64,
    rows: usize,
}

impl RowStamp {
    fn covers(self, pending: Self) -> bool {
        self.id == pending.id && self.revision == pending.revision && self.rows >= pending.rows
    }
}

#[derive(Debug)]
struct PaintBuffer {
    buffer: wgpu::Buffer,
    binding: wgpu::BindGroup,
    owner: Option<u64>,
    uploaded: [Option<RowStamp>; 2],
    // Exact fallback for a draw list whose identity or revision has not been seen.
    shadow: Vec<u8>,
}

impl PaintBuffer {
    fn has_rows(&mut self, stamp: RowStamp, bytes: &[u8]) -> bool {
        if self.uploaded.iter().flatten().any(|old| old.covers(stamp)) {
            return true;
        }
        if self.uploaded[0].is_none() || !self.shadow.starts_with(bytes) {
            return false;
        }
        let keep = self
            .uploaded
            .into_iter()
            .flatten()
            .find(|old| old.id != stamp.id);
        self.uploaded = [Some(stamp), keep];
        true
    }
}

#[derive(Debug, Default)]
struct PaintTable {
    slots: [Option<PaintBuffer>; 2],
    active: usize,
}

impl PaintTable {
    fn select(&mut self, stamp: RowStamp, bytes: &[u8]) -> bool {
        let recent = [self.active, 1 - self.active];
        if let Some(hit) = recent.into_iter().find(|&index| {
            self.slots[index]
                .as_mut()
                .is_some_and(|buffer| buffer.has_rows(stamp, bytes))
        }) {
            self.active = hit;
            return true;
        }
        // Update a list's own storage in place and otherwise evict the least recently used slot.
        self.active = recent
            .into_iter()
            .find(|&index| {
                self.slots[index]
                    .as_ref()
                    .is_some_and(|buffer| buffer.owner == Some(stamp.id))
            })
            .unwrap_or(1 - self.active);
        false
    }

    fn active(&self) -> &PaintBuffer {
        self.slots[self.active]
            .as_ref()
            .expect("prepared indexed paint buffer")
    }
}

#[derive(Debug, Default)]
pub(super) struct PaintBuffers([PaintTable; 2]);

impl PaintBuffers {
    pub(super) fn binding(&self, kind: IndexedPaint) -> &wgpu::BindGroup {
        &self.0[kind as usize].active().binding
    }
}

#[derive(Debug, Default)]
pub(super) struct PaintUploads {
    pending: [Option<RowStamp>; 2],
    pub(super) bytes: u64,
}

impl PaintUploads {
    pub(super) fn submitted(self, buffers: &mut Option<Box<PaintBuffers>>) {
        if let Some(buffers) = buffers {
            for (table, pending) in buffers.0.iter_mut().zip(self.pending) {
                if let (Some(buffer), Some(pending)) = (&mut table.slots[table.active], pending) {
                    buffer.uploaded[0] = Some(pending);
                }
            }
        }
    }
}

impl WgpuUiRenderer {
    pub(super) fn stage_paint(
        &self,
        buffers: &mut Option<Box<PaintBuffers>>,
        used: [bool; 2],
        payloads: Option<&PaintPayloadBuffer>,
        limits: &wgpu::Limits,
        upload: &mut impl FnMut(&wgpu::Buffer, u64, &[u8]) -> Result<(), RenderError>,
    ) -> Result<PaintUploads, RenderError> {
        let mut uploads = PaintUploads::default();
        if used == [false; 2] {
            return Ok(uploads);
        }
        if limits.max_storage_buffers_per_shader_stage < 3
            || (used[IndexedPaint::BgImage as usize] && limits.max_samplers_per_shader_stage < 3)
        {
            return Err(RenderError::UnsupportedIndexedPaint);
        }
        let payloads = payloads.ok_or(RenderError::InvalidDrawPayload)?;
        let key = payloads.cache_key();
        let tables = [
            payloads.gradient_ssbo_bytes(),
            payloads.bg_image_ssbo_bytes(),
        ];
        let limit = limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size)
            & !(wgpu::COPY_BUFFER_ALIGNMENT - 1);
        // Validate both active tables before either binding or its cached bytes can change.
        for (&used, table) in used.iter().zip(tables) {
            if used {
                if table.is_empty() {
                    return Err(RenderError::InvalidDrawPayload);
                }
                if table.len() as u64 > limit {
                    return Err(RenderError::PaintBufferFull);
                }
            }
        }
        let buffers = buffers.get_or_insert_with(Box::default);
        for kind in IndexedPaint::ALL {
            let index = kind as usize;
            if !used[index] {
                continue;
            }
            let stamp = RowStamp {
                id: key.id,
                revision: key.revisions[index],
                rows: key.lengths[index],
            };
            let bytes = tables[index];
            let size = bytes.len() as u64;
            let table = &mut buffers.0[index];
            if table.select(stamp, bytes) {
                continue;
            }
            let slot = &mut table.slots[table.active];
            let create = || {
                let capacity = size.checked_next_power_of_two().unwrap_or(limit).min(limit);
                self.shaders
                    .paint_layout(self, kind)
                    .create_buffer(&self.device, kind, capacity)
            };
            let buffer = slot.get_or_insert_with(create);
            if size > buffer.buffer.size() {
                let shadow = std::mem::take(&mut buffer.shadow);
                *buffer = PaintBuffer { shadow, ..create() };
            }
            // A failed or abandoned submission can overwrite only some of the old tables.
            // Publish the new keys after every write succeeds and a staging encoder is submitted.
            buffer.owner = Some(stamp.id);
            buffer.uploaded = [None; 2];
            upload(&buffer.buffer, 0, bytes)?;
            buffer.shadow.clear();
            buffer.shadow.extend_from_slice(bytes);
            uploads.pending[index] = Some(stamp);
            uploads.bytes += size;
        }
        Ok(uploads)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
