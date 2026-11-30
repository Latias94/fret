use std::sync::Arc;

use fret_render::{AlphaMode, ColorTransfer};
use rustc_hash::FxHashMap;
use wgpu::util::DeviceExt;

use super::VelloLayerOptions;
use crate::{ExternalTextureDesc, TextureSamplerDesc};

pub(super) fn backing_size(
    [width, height]: [u16; 2],
    previous: Option<wgpu::Extent3d>,
    limit: u32,
) -> wgpu::Extent3d {
    let limit = limit.min(u32::from(u16::MAX));
    let bucket = |side: u16, previous: u32| {
        let next = u32::from(side).next_power_of_two().min(limit);
        // Keep the larger bucket around a resize boundary. Shrink once it is clearly oversized.
        if previous >= next && previous < 4 * next {
            previous
        } else {
            next
        }
    };
    wgpu::Extent3d {
        width: bucket(width, previous.map_or(0, |size| size.width)),
        height: bucket(height, previous.map_or(0, |size| size.height)),
        depth_or_array_layers: 1,
    }
}

#[derive(Debug, Clone)]
pub(super) struct LayerTarget {
    pub(super) texture: ExternalTextureDesc,
    pub(super) attachment: wgpu::TextureView,
    pub(super) depth: Option<wgpu::TextureView>,
}

impl LayerTarget {
    pub(super) fn new(
        device: &wgpu::Device,
        size: wgpu::Extent3d,
        options: VelloLayerOptions,
    ) -> Self {
        let format = options.format.texture_format();
        let levels = if options.mipmaps {
            size.max_mips(wgpu::TextureDimension::D2)
        } else {
            1
        };
        let texture = color_texture(device, "Fret Vello layer", size, format, levels);
        let view = texture.create_view(&Default::default());
        let attachment = if levels == 1 {
            view.clone()
        } else {
            mip_view(&texture, 0)
        };
        let transfer = if options.linear_output() {
            ColorTransfer::Linear
        } else {
            ColorTransfer::Srgb
        };
        let sampler = TextureSamplerDesc {
            mipmap_filter: if options.mipmaps {
                wgpu::MipmapFilterMode::Linear
            } else {
                wgpu::MipmapFilterMode::Nearest
            },
            ..TextureSamplerDesc::LINEAR
        };
        let depth = options.depth.then(|| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("Fret Vello depth"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Depth24Plus,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        });
        Self {
            texture: ExternalTextureDesc::new(view, transfer, AlphaMode::Premultiplied, sampler)
                .with_owner(Arc::new(texture)),
            attachment,
            depth,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct TargetConversion {
    raster: FxHashMap<wgpu::Extent3d, wgpu::TextureView>,
    shader: Option<wgpu::ShaderModule>,
    pipelines: FxHashMap<(wgpu::TextureFormat, OutputPass), wgpu::RenderPipeline>,
}

impl TargetConversion {
    pub(super) fn raster_view(
        &mut self,
        device: &wgpu::Device,
        size: wgpu::Extent3d,
    ) -> wgpu::TextureView {
        self.raster
            .entry(size)
            .or_insert_with(|| {
                color_texture(
                    device,
                    "Fret Vello conversion source",
                    size,
                    wgpu::TextureFormat::Rgba16Float,
                    1,
                )
                .create_view(&Default::default())
            })
            .clone()
    }

    pub(super) fn write(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        target: &LayerTarget,
        extent: [u32; 2],
    ) {
        let texture = target.texture.view.texture();
        let extent = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Fret Vello scene extent"),
            contents: bytemuck::bytes_of(&extent),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let output = match target.texture.transfer {
            ColorTransfer::Linear => OutputPass::Linear,
            ColorTransfer::Srgb => OutputPass::Pad,
        };
        let pipeline = self.pipeline(device, texture.format(), output);
        encode_pass(
            device,
            encoder,
            pipeline,
            source,
            &target.attachment,
            Some(&extent),
        );

        if texture.mip_level_count() > 1 {
            let pipeline = self.pipeline(device, texture.format(), OutputPass::Mip);
            let mut source = target.attachment.clone();
            for level in 1..texture.mip_level_count() {
                let view = mip_view(texture, level);
                encode_pass(device, encoder, pipeline, &source, &view, None);
                source = view;
            }
        }
    }

    fn pipeline(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        pass: OutputPass,
    ) -> &wgpu::RenderPipeline {
        let shader = self.shader.get_or_insert_with(|| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("Fret Vello output"),
                source: wgpu::ShaderSource::Wgsl(
                    include_str!("../shaders/vello_resolve.wgsl").into(),
                ),
            })
        });
        self.pipelines.entry((format, pass)).or_insert_with(|| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Fret Vello output"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some(match pass {
                        OutputPass::Linear => "fs_color",
                        OutputPass::Pad => "fs_pad",
                        OutputPass::Mip => "fs_mip",
                    }),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum OutputPass {
    Linear,
    Pad,
    Mip,
}

fn color_texture(
    device: &wgpu::Device,
    label: &str,
    size: wgpu::Extent3d,
    format: wgpu::TextureFormat,
    mip_level_count: u32,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

fn mip_view(texture: &wgpu::Texture, base_mip_level: u32) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        base_mip_level,
        mip_level_count: Some(1),
        ..Default::default()
    })
}

fn encode_pass(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    source: &wgpu::TextureView,
    target: &wgpu::TextureView,
    extent: Option<&wgpu::Buffer>,
) {
    let texture_entry = wgpu::BindGroupEntry {
        binding: 0,
        resource: wgpu::BindingResource::TextureView(source),
    };
    let extent_entry = extent.map(|buffer| wgpu::BindGroupEntry {
        binding: 1,
        resource: buffer.as_entire_binding(),
    });
    let entries = match extent_entry {
        Some(extent) => &[texture_entry, extent][..],
        None => &[texture_entry],
    };
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Fret Vello output"),
        layout: &pipeline.get_bind_group_layout(0),
        entries,
    });
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("Fret Vello output"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, &group, &[]);
    pass.draw(0..3, 0..1);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::vello_layer::{VelloLayerId, VelloLayerRenderer, vello_gpu};

    #[test]
    fn conversion_reuses_dirty_layer_buckets_until_reset() {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let mut layers = VelloLayerRenderer::new(&device, &queue);
        let bindings = vello_gpu::TextureBindings::new();
        let scenes = [
            vello_gpu::Scene::new(48, 26),
            vello_gpu::Scene::new(26, 48),
            vello_gpu::Scene::new(60, 29),
        ];
        let render = |layers: &mut VelloLayerRenderer, revision, order: [usize; 3]| {
            let mut encoder = device.create_command_encoder(&Default::default());
            let mut prepass = layers.begin_prepass();
            for index in order {
                prepass
                    .render(
                        &mut encoder,
                        VelloLayerId(index as u32),
                        revision,
                        &scenes[index],
                        &bindings,
                        VelloLayerOptions::default(),
                    )
                    .unwrap();
            }
            prepass.submitted(&queue.submit([encoder.finish()]));
        };
        render(&mut layers, 1, [0, 1, 2]);
        let original = layers.conversion.raster.clone();
        assert_eq!(original.len(), 2, "wide and tall backing buckets");
        render(&mut layers, 2, [2, 1, 0]);
        assert_eq!(layers.conversion.raster, original);
        assert_eq!(layers.clear().len(), 3);
        assert_eq!(layers.conversion.raster, original);
        assert!(layers.reset_and_shrink().is_empty());
        assert!(layers.conversion.raster.is_empty());
        render(&mut layers, 3, [0, 1, 2]);
        assert_eq!(layers.conversion.raster.len(), original.len());
        for (size, view) in original {
            assert_ne!(layers.conversion.raster[&size], view);
        }
    }
}
