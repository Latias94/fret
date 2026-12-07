use std::sync::Arc;

use fret_render::{AlphaMode, ColorTransfer};
use rustc_hash::FxHashMap;

use super::VelloLayerOptions;
use crate::renderer::bucket_extent;
use crate::{ExternalTextureDesc, TextureSamplerDesc};

pub(super) fn backing_size(
    [width, height]: [u16; 2],
    previous: Option<wgpu::Extent3d>,
    limit: u32,
) -> wgpu::Extent3d {
    bucket_extent(
        [u32::from(width), u32::from(height)],
        previous,
        limit.min(u32::from(u16::MAX)),
    )
}

#[derive(Debug, Clone)]
pub(super) struct LayerTarget {
    pub(super) texture: ExternalTextureDesc,
    resolve: Arc<ResolveTarget>,
    pub(super) depth: Option<wgpu::TextureView>,
}

#[derive(Debug)]
struct ResolveTarget {
    attachment: wgpu::TextureView,
    group: wgpu::BindGroup,
    extent: wgpu::Buffer,
    mips: Vec<(wgpu::TextureView, wgpu::BindGroup)>,
}

impl TargetConversion {
    pub(super) fn layer_target(
        &mut self,
        device: &wgpu::Device,
        size: wgpu::Extent3d,
        options: VelloLayerOptions,
        source: &wgpu::TextureView,
    ) -> LayerTarget {
        let format = options.format.texture_format();
        let levels = if options.mipmaps {
            size.max_mips(wgpu::TextureDimension::D2)
        } else {
            1
        };
        let texture = color_texture(device, "Fret Vello layer", size, format, levels);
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
        let view = texture.create_view(&Default::default());
        let attachment = if levels == 1 {
            view.clone()
        } else {
            mip_view(&texture, 0)
        };
        let sampled = ExternalTextureDesc::from_default_view(
            view,
            transfer,
            AlphaMode::Premultiplied,
            sampler,
        );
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
        let output = if options.linear_output() {
            OutputPass::Linear
        } else {
            OutputPass::Pad
        };
        let extent = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fret Vello scene extent"),
            size: size_of::<[u32; 2]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let pipeline = self.pipeline(device, format, output);
        let group = output_binding(device, pipeline, source, Some(&extent));
        let mut mips = Vec::with_capacity(levels.saturating_sub(1) as usize);
        if levels > 1 {
            let pipeline = self.pipeline(device, format, OutputPass::Mip);
            for level in 1..levels {
                let view = mip_view(&texture, level);
                let source = mips.last().map_or(&attachment, |(view, _)| view);
                let binding = output_binding(device, pipeline, source, None);
                mips.push((view, binding));
            }
        }
        LayerTarget {
            texture: sampled,
            resolve: Arc::new(ResolveTarget {
                attachment,
                group,
                extent,
                mips,
            }),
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
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &LayerTarget,
        extent: [u32; 2],
    ) {
        let format = target.texture.texture().format();
        let output = match target.texture.transfer {
            ColorTransfer::Linear => OutputPass::Linear,
            ColorTransfer::Srgb => OutputPass::Pad,
        };
        let resolve = &target.resolve;
        queue.write_buffer(&resolve.extent, 0, bytemuck::bytes_of(&extent));
        let pipeline = self.pipeline(device, format, output);
        encode_pass(encoder, pipeline, &resolve.attachment, &resolve.group);
        if !resolve.mips.is_empty() {
            let pipeline = self.pipeline(device, format, OutputPass::Mip);
            for (target, group) in &resolve.mips {
                encode_pass(encoder, pipeline, target, group);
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

fn output_binding(
    device: &wgpu::Device,
    pipeline: &wgpu::RenderPipeline,
    source: &wgpu::TextureView,
    extent: Option<&wgpu::Buffer>,
) -> wgpu::BindGroup {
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
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Fret Vello output"),
        layout: &pipeline.get_bind_group_layout(0),
        entries,
    })
}

fn encode_pass(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    target: &wgpu::TextureView,
    group: &wgpu::BindGroup,
) {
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
    pass.set_bind_group(0, group, &[]);
    pass.draw(0..3, 0..1);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::vello_layer::{VelloLayerId, VelloLayerRenderer, vello_gpu};

    #[test]
    fn conversion_reuses_dirty_layer_buckets_until_reset() {
        let instance = wgpu::Instance::default();
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            eprintln!("Skipping fret-wgpu vello layer test: no GPU adapter");
            return;
        };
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
                        VelloLayerOptions {
                            mipmaps: true,
                            ..VelloLayerOptions::default()
                        },
                    )
                    .unwrap();
            }
            prepass.submitted(&queue.submit([encoder.finish()]));
        };
        render(&mut layers, 1, [0, 1, 2]);
        let original = layers.conversion.raster.clone();
        let resolve = layers.layers[&VelloLayerId(0)].target.resolve.clone();
        assert!(!resolve.mips.is_empty());
        assert_eq!(original.len(), 2, "wide and tall backing buckets");
        render(&mut layers, 2, [2, 1, 0]);
        assert_eq!(layers.conversion.raster, original);
        assert!(Arc::ptr_eq(
            &layers.layers[&VelloLayerId(0)].target.resolve,
            &resolve
        ));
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
