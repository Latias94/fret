//! Device-shared bindings and pipelines, plus per-surface globals slots.

use std::{
    any::Any,
    mem::size_of,
    num::NonZeroU64,
    sync::{Arc, Mutex, PoisonError},
};

use bytemuck::{Pod, Zeroable};
use fret_render::{AlphaMode, ColorTransfer};

use super::{Matrix, clip::GpuClip, instances::MaterialInstance};

const CACHED_UNIFORMS_PER_TRANSFORM: usize = 4;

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
    pub glyph_tuning: [f32; 2],
    pub reserved: [u32; 2],
}

#[derive(Debug)]
struct UniformSlot {
    buffer: wgpu::Buffer,
    binding: wgpu::BindGroup,
    globals: Globals,
    in_flight: Arc<()>,
}

#[derive(Debug, Default)]
pub(super) struct Uniforms {
    by_transform: Vec<Vec<UniformSlot>>,
}

impl Uniforms {
    pub(super) fn truncate(&mut self, transforms: usize) {
        self.by_transform.truncate(transforms);
    }

    pub(super) fn bind(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        (layout, buffers): (&wgpu::BindGroupLayout, &FrameBuffers),
        pass: &mut wgpu::RenderPass<'_>,
        transform: usize,
        globals: Globals,
    ) {
        if self.by_transform.len() <= transform {
            self.by_transform.resize_with(transform + 1, Vec::new);
        }
        let slots = &mut self.by_transform[transform];
        if let Some(slot) = slots.iter().find(|slot| slot.globals == globals) {
            slot.bind(pass);
            return;
        }
        // The renderer lock serializes acquisitions. Only command buffers own other references.
        if let Some(slot) = slots
            .iter_mut()
            .find(|slot| Arc::strong_count(&slot.in_flight) == 1)
        {
            queue.write_buffer(&slot.buffer, 0, bytemuck::bytes_of(&globals));
            slot.globals = globals;
            slot.bind(pass);
            return;
        }

        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fret surface globals"),
            size: size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&buffer, 0, bytemuck::bytes_of(&globals));
        let binding = buffers.bind_group(device, layout, &buffer);
        if slots.len() < CACHED_UNIFORMS_PER_TRANSFORM {
            let slot = UniformSlot {
                buffer,
                binding,
                globals,
                in_flight: Arc::new(()),
            };
            slot.bind(pass);
            slots.push(slot);
        } else {
            // The recorded pass owns this extra binding when all cached slots are in flight.
            pass.set_bind_group(0, &binding, &[0]);
        }
    }
}

impl UniformSlot {
    fn bind(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_bind_group(0, &self.binding, &[0]);
        // Also releases the slot if the caller discards the command buffer before submission.
        let in_flight = Arc::clone(&self.in_flight);
        pass.on_submitted_work_done(move || drop(in_flight));
    }
}

pub(super) fn frame_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let entry = |binding, ty, size, has_dynamic_offset| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset,
            min_binding_size: NonZeroU64::new(size as u64),
        },
        count: None,
    };
    let storage = wgpu::BufferBindingType::Storage { read_only: true };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Fret frame layout"),
        entries: &[
            entry(
                0,
                wgpu::BufferBindingType::Uniform,
                size_of::<Globals>(),
                true,
            ),
            entry(1, storage, size_of::<MaterialInstance>(), false),
            entry(2, storage, size_of::<GpuClip>(), false),
        ],
    })
}

#[derive(Debug)]
pub(super) struct FrameBuffers {
    pub instances: wgpu::Buffer,
    pub clips: wgpu::Buffer,
}

impl FrameBuffers {
    pub fn new(device: &wgpu::Device) -> Self {
        Self {
            instances: storage_buffer(
                device,
                size_of::<MaterialInstance>() as u64,
                "Fret instances",
            ),
            clips: storage_buffer(device, size_of::<GpuClip>() as u64, "Fret clips"),
        }
    }

    pub fn grow(
        &mut self,
        device: &wgpu::Device,
        instance_bytes: u64,
        clip_bytes: u64,
        limit: u64,
    ) -> bool {
        let mut grew = false;
        for (buffer, bytes, label) in [
            (&mut self.instances, instance_bytes, "Fret instances"),
            (&mut self.clips, clip_bytes, "Fret clips"),
        ] {
            if bytes > buffer.size() {
                *buffer = storage_buffer(device, bytes.next_power_of_two().min(limit), label);
                grew = true;
            }
        }
        grew
    }

    pub fn bind_group(
        &self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Fret frame binding"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: globals,
                        offset: 0,
                        size: NonZeroU64::new(size_of::<Globals>() as u64),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.instances.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.clips.as_entire_binding(),
                },
            ],
        })
    }
}

fn storage_buffer(device: &wgpu::Device, size: u64, label: &str) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

pub(super) fn texture_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Fret texture layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}

pub(crate) fn texture_binding(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Fret texture binding"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

/// Addressing and filtering for a registered 2D texture view.
/// Defaults to clamp-to-edge and nearest filtering. `ClampToBorder` requires the
/// corresponding optional wgpu device feature.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct TextureSamplerDesc {
    pub address_mode_u: wgpu::AddressMode,
    pub address_mode_v: wgpu::AddressMode,
    pub mag_filter: wgpu::FilterMode,
    pub min_filter: wgpu::FilterMode,
    pub mipmap_filter: wgpu::MipmapFilterMode,
}

impl TextureSamplerDesc {
    /// Clamp-to-edge with bilinear sampling and nearest mip selection.
    pub const LINEAR: Self = Self {
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
    };

    pub(super) fn create(self, device: &wgpu::Device) -> wgpu::Sampler {
        device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Fret texture sampler"),
            address_mode_u: self.address_mode_u,
            address_mode_v: self.address_mode_v,
            mag_filter: self.mag_filter,
            min_filter: self.min_filter,
            mipmap_filter: self.mipmap_filter,
            ..Default::default()
        })
    }
}

/// A filterable 2D view used by an external-texture or sprite draw.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ExternalTextureDesc {
    pub view: wgpu::TextureView,
    pub transfer: ColorTransfer,
    pub alpha: AlphaMode,
    pub sampler: TextureSamplerDesc,
    /// Optional lease on the caller's backing resource, for example a pooled render target.
    pub owner: Option<TextureLease>,
}

/// A caller-owned resource retained until its recorded passes finish.
#[cfg(not(target_arch = "wasm32"))]
pub type TextureLease = Arc<dyn Any + Send + Sync>;
/// A caller-owned resource retained on the WebGPU thread until its recorded passes finish.
#[cfg(target_arch = "wasm32")]
pub type TextureLease = Arc<dyn Any>;

impl ExternalTextureDesc {
    pub fn new(
        view: wgpu::TextureView,
        transfer: ColorTransfer,
        alpha: AlphaMode,
        sampler: TextureSamplerDesc,
    ) -> Self {
        Self {
            view,
            transfer,
            alpha,
            sampler,
            owner: None,
        }
    }

    pub fn with_owner(mut self, owner: TextureLease) -> Self {
        self.owner = Some(owner);
        self
    }

    pub fn with(mut self, edit: impl FnOnce(&mut Self)) -> Self {
        edit(&mut self);
        self
    }

    /// Samples the default view of an owned texture and retains its backing resource.
    pub fn from_texture(
        texture: wgpu::Texture,
        transfer: ColorTransfer,
        alpha: AlphaMode,
        sampler: TextureSamplerDesc,
    ) -> Self {
        Self::new(
            texture.create_view(&Default::default()),
            transfer,
            alpha,
            sampler,
        )
        .with_owner(Arc::new(texture))
    }

    pub(super) fn sample_flags(&self) -> u32 {
        u32::from(self.alpha == AlphaMode::Premultiplied)
            | (u32::from(self.transfer == ColorTransfer::Srgb) << 1)
    }
}

#[derive(Debug, Clone)]
pub(super) struct TextureBinding {
    pub group: wgpu::BindGroup,
    pub owner: Option<TextureLease>,
}

#[derive(Debug)]
pub(super) struct TextureSlot {
    pub revision: u64,
    pub flags: u32,
    binding: Arc<Mutex<Option<TextureBinding>>>,
    #[cfg(feature = "vello")]
    staged: Option<Mutex<Option<TextureBinding>>>,
}

impl TextureSlot {
    pub(super) fn new(revision: u64, flags: u32, binding: TextureBinding) -> Self {
        Self {
            revision,
            flags,
            binding: Arc::new(Mutex::new(Some(binding))),
            #[cfg(feature = "vello")]
            staged: None,
        }
    }

    pub(super) fn replace_binding(&self, binding: TextureBinding) {
        #[cfg(feature = "vello")]
        if let Some(staged) = &self.staged {
            let mut pending = staged.lock().unwrap_or_else(PoisonError::into_inner);
            if pending.is_some() {
                let old = pending.replace(binding);
                drop(pending);
                drop(old);
                return;
            }
        }
        let old = self
            .binding
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(binding);
        drop(old);
    }

    #[cfg(feature = "vello")]
    pub(super) fn staged(
        revision: u64,
        flags: u32,
        binding: TextureBinding,
        original: Option<&Self>,
    ) -> Self {
        Self {
            revision,
            flags,
            binding: original.filter(|slot| slot.flags == flags).map_or_else(
                || Arc::new(Mutex::new(None)),
                |slot| Arc::clone(&slot.binding),
            ),
            staged: Some(Mutex::new(Some(binding))),
        }
    }

    #[cfg(feature = "vello")]
    pub(super) fn finish_staging(&self, publish: bool) {
        if let Some(staged) = &self.staged {
            let candidate = staged.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(binding) = candidate.filter(|_| publish) {
                self.replace_binding(binding);
            }
        }
    }

    fn current_binding(&self) -> Option<TextureBinding> {
        #[cfg(feature = "vello")]
        if let Some(staged) = &self.staged
            && let Some(binding) = staged
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        {
            return Some(binding);
        }
        self.binding
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn bind(&self, pass: &mut wgpu::RenderPass<'_>) -> bool {
        let Some(binding) = self.current_binding() else {
            return false;
        };
        pass.set_bind_group(1, &binding.group, &[]);
        if let Some(owner) = binding.owner {
            #[cfg(target_arch = "wasm32")]
            let owner = web_lease::PendingLease::new(owner);
            pass.on_submitted_work_done(move || drop(owner));
        }
        true
    }
}

#[cfg(target_arch = "wasm32")]
mod web_lease {
    use std::{
        cell::RefCell,
        sync::atomic::{AtomicU64, Ordering},
    };

    use rustc_hash::FxHashMap;

    use super::TextureLease;

    thread_local! {
        static LEASES: RefCell<FxHashMap<u64, TextureLease>> = RefCell::default();
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);

    // wgpu takes a Send completion closure even though WebGPU runs it on the owning thread.
    // Capturing this ID also releases an unsubmitted lease when its command buffer is dropped.
    pub(super) struct PendingLease(u64);

    impl PendingLease {
        pub(super) fn new(owner: TextureLease) -> Self {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            LEASES.with(|leases| leases.borrow_mut().insert(id, owner));
            Self(id)
        }
    }

    impl Drop for PendingLease {
        fn drop(&mut self) {
            // A user-owned lease may itself drop a submission. Release the borrow first.
            let _ = LEASES.try_with(|leases| leases.borrow_mut().remove(&self.0));
        }
    }
}
