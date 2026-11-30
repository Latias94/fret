//! Device-shared bindings and pipelines, plus per-surface globals slots.

use std::{
    any::Any,
    mem::size_of,
    num::NonZeroU64,
    sync::{Arc, Mutex},
};

use bytemuck::{Pod, Zeroable};
use fret_render::{AlphaMode, ColorTransfer, QUAD_SHADER_PRELUDE};

use super::{Matrix, PassTargetKey};

const CACHED_UNIFORMS_PER_TRANSFORM: usize = 4;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(super) struct Globals {
    pub view_proj: Matrix,
    pub viewport_size: [f32; 2],
    pub scale_factor: f32,
    pub target_encoding: u32,
    pub gamma: f32,
    pub contrast: f32,
    pub hdr_white_scale: f32,
    pub padding: f32,
    pub local_transform: Matrix,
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
        layout: &wgpu::BindGroupLayout,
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
        let binding = buffer_binding(device, layout, &buffer);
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
            pass.set_bind_group(0, &binding, &[]);
        }
    }
}

impl UniformSlot {
    fn bind(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_bind_group(0, &self.binding, &[]);
        // Also releases the slot if the caller discards the command buffer before submission.
        let in_flight = Arc::clone(&self.in_flight);
        pass.on_submitted_work_done(move || drop(in_flight));
    }
}

pub(super) fn buffer_layout(
    device: &wgpu::Device,
    ty: wgpu::BufferBindingType,
    size: usize,
) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Fret buffer layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty,
                has_dynamic_offset: false,
                min_binding_size: NonZeroU64::new(size as u64),
            },
            count: None,
        }],
    })
}

fn buffer_binding(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    buffer: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Fret buffer binding"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }],
    })
}

pub(super) fn instance_buffer(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    size: u64,
) -> (wgpu::Buffer, wgpu::BindGroup) {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Fret UI instances"),
        size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let binding = buffer_binding(device, layout, &buffer);
    (buffer, binding)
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

pub(super) type PipelineSet = [wgpu::RenderPipeline; 4];

#[derive(Debug)]
pub(super) struct BuiltinShaders {
    shaders: [(wgpu::ShaderModule, wgpu::PipelineLayout); 4],
}

impl BuiltinShaders {
    const SOURCES: [(&str, &str); 4] = [
        ("Fret SDF quad", include_str!("../shaders/sdf_quad.wgsl")),
        ("Fret sprite", include_str!("../shaders/sprite.wgsl")),
        ("Fret glyph", include_str!("../shaders/glyph.wgsl")),
        (
            "Fret external texture",
            include_str!("../shaders/external_texture.wgsl"),
        ),
    ];

    pub(super) fn new(device: &wgpu::Device, layouts: [&wgpu::BindGroupLayout; 3]) -> Self {
        let layouts = layouts.map(Some);
        let shaders = std::array::from_fn(|index| {
            let (label, source) = Self::SOURCES[index];
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(format!("{QUAD_SHADER_PRELUDE}\n{source}").into()),
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &layouts[..if index == 0 { 2 } else { 3 }],
                immediate_size: 0,
            });
            (module, layout)
        });
        Self { shaders }
    }

    pub(super) fn pipelines(&self, device: &wgpu::Device, target: PassTargetKey) -> PipelineSet {
        std::array::from_fn(|index| {
            let (module, layout) = &self.shaders[index];
            pipeline(
                device,
                layout,
                module,
                Self::SOURCES[index].0,
                target,
                wgpu::PrimitiveTopology::TriangleStrip,
                wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
            )
        })
    }
}

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    label: &str,
    target: PassTargetKey,
    topology: wgpu::PrimitiveTopology,
    blend: wgpu::BlendState,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            topology,
            ..Default::default()
        },
        depth_stencil: target.depth_format.map(|format| wgpu::DepthStencilState {
            format,
            depth_write_enabled: Some(false),
            depth_compare: target.effective_depth_compare(),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: target.sample_count,
            ..Default::default()
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: target.color_format,
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// A filterable 2D view used by an external-texture or sprite draw.
#[derive(Debug, Clone)]
pub struct ExternalTextureDesc {
    pub view: wgpu::TextureView,
    pub transfer: ColorTransfer,
    pub alpha: AlphaMode,
    pub filter: wgpu::FilterMode,
    /// Optional lease on the caller's backing resource, for example a pooled render target.
    pub owner: Option<Arc<dyn Any + Send + Sync>>,
}

impl ExternalTextureDesc {
    pub(super) fn sample_flags(&self) -> u32 {
        u32::from(self.alpha == AlphaMode::Premultiplied)
            | (u32::from(self.transfer == ColorTransfer::Srgb) << 1)
    }
}

#[derive(Debug)]
pub(super) struct TextureBinding {
    pub group: wgpu::BindGroup,
    pub owner: Option<Arc<dyn Any + Send + Sync>>,
}

#[derive(Debug)]
pub(super) struct TextureSlot {
    pub flags: u32,
    pub binding: Mutex<TextureBinding>,
}

impl TextureSlot {
    pub(super) fn bind(&self, pass: &mut wgpu::RenderPass<'_>) {
        let binding = self.binding.lock().expect("texture binding lock poisoned");
        pass.set_bind_group(2, &binding.group, &[]);
        if let Some(owner) = binding.owner.clone() {
            pass.on_submitted_work_done(move || drop(owner));
        }
    }
}
