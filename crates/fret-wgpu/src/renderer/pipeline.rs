//! Built-in pipeline creation and layer blend states.

use super::{PassTargetKey, primitive_shader::PRIMITIVE_SHADER_PRELUDE};
use fret_render::{BlendMode, FRAME_SHADER_PRELUDE};

pub(super) type PipelineSet = [wgpu::RenderPipeline; 4];

#[derive(Debug)]
pub(super) struct LayerBlendPipelines {
    pub(super) first: wgpu::RenderPipeline,
    pub(super) second: Option<wgpu::RenderPipeline>,
}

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

    pub(super) fn new(
        device: &wgpu::Device,
        frame: &wgpu::BindGroupLayout,
        textures: &wgpu::BindGroupLayout,
    ) -> Self {
        let layouts = [Some(frame), Some(textures)];
        let shaders = std::array::from_fn(|index| {
            let (label, source) = Self::SOURCES[index];
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(
                    format!("{FRAME_SHADER_PRELUDE}\n{PRIMITIVE_SHADER_PRELUDE}\n{source}").into(),
                ),
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &layouts[..if index == 0 { 1 } else { 2 }],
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
                "vs_main",
                (
                    "fs_main",
                    Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                ),
            )
        })
    }

    pub(super) fn external_shader(&self) -> &wgpu::ShaderModule {
        &self.shaders[3].0
    }

    pub(super) fn scene_layer(
        &self,
        device: &wgpu::Device,
        layout: &wgpu::PipelineLayout,
        target: PassTargetKey,
    ) -> LayerBlendPipelines {
        let (module, _) = &self.shaders[3];
        let create = |key, entry, src_factor, dst_factor| {
            let weight = wgpu::BlendComponent {
                src_factor,
                dst_factor,
                operation: wgpu::BlendOperation::Add,
            };
            pipeline(
                device,
                layout,
                module,
                "Fret scene-backed layer",
                key,
                "vs_main",
                (
                    entry,
                    Some(wgpu::BlendState {
                        color: weight,
                        alpha: weight,
                    }),
                ),
            )
        };
        LayerBlendPipelines {
            first: create(
                target.with_read_only_depth_stencil(),
                "fs_scene_mask",
                wgpu::BlendFactor::Zero,
                wgpu::BlendFactor::OneMinusSrcAlpha,
            ),
            second: Some(create(
                target,
                "fs_scene_source",
                wgpu::BlendFactor::One,
                wgpu::BlendFactor::One,
            )),
        }
    }

    pub(super) fn layer_blend(
        &self,
        device: &wgpu::Device,
        target: PassTargetKey,
        mode: BlendMode,
    ) -> LayerBlendPipelines {
        use wgpu::{BlendComponent, BlendFactor as F, BlendOperation, BlendState};
        let blend = |src_factor, dst_factor| BlendComponent {
            src_factor,
            dst_factor,
            operation: BlendOperation::Add,
        };
        let (module, layout) = &self.shaders[3];
        let create = |key, label, entry, color, alpha| {
            pipeline(
                device,
                layout,
                module,
                label,
                key,
                "vs_main",
                (entry, Some(BlendState { color, alpha })),
            )
        };
        let over_alpha = blend(F::One, F::OneMinusSrcAlpha);
        let (first, second) = match mode {
            BlendMode::SrcOver => unreachable!("SrcOver uses the external texture pipeline"),
            BlendMode::Screen => (
                create(
                    target.with_read_only_depth_stencil(),
                    "Fret screen mask",
                    "fs_screen_mask",
                    blend(F::Zero, F::OneMinusSrc),
                    blend(F::Zero, F::One),
                ),
                Some(create(
                    target,
                    "Fret screen source",
                    "fs_main",
                    blend(F::One, F::One),
                    over_alpha,
                )),
            ),
            BlendMode::Additive => (
                create(
                    target,
                    "Fret additive layer",
                    "fs_main",
                    blend(F::One, F::One),
                    over_alpha,
                ),
                None,
            ),
            // With premultiplied colors S and D, multiply is
            // D * (1 - Sa + S) + S * (1 - Da). Keep Da intact during the first draw.
            BlendMode::Multiply => (
                create(
                    target.with_read_only_depth_stencil(),
                    "Fret multiply mask",
                    "fs_multiply_mask",
                    blend(F::Zero, F::OneMinusSrc),
                    blend(F::Zero, F::One),
                ),
                Some(create(
                    target,
                    "Fret multiply source",
                    "fs_main",
                    blend(F::OneMinusDstAlpha, F::One),
                    over_alpha,
                )),
            ),
        };
        LayerBlendPipelines { first, second }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn shaders_validate_with_default_naga_capabilities() {
    use wgpu::naga::{
        front::wgsl,
        valid::{Capabilities, ValidationFlags, Validator},
    };

    let validate = |name: &str, source: &str| {
        let module = wgsl::parse_str(source)
            .unwrap_or_else(|err| panic!("{name}\n{}", err.emit_to_string(source)));
        Validator::new(ValidationFlags::all(), Capabilities::default())
            .validate(&module)
            .unwrap_or_else(|err| panic!("{name}\n{}", err.emit_to_string(source)));
    };
    validate("QUAD_SHADER_PRELUDE", fret_render::QUAD_SHADER_PRELUDE);
    for (name, source) in BuiltinShaders::SOURCES {
        validate(
            name,
            &format!("{FRAME_SHADER_PRELUDE}\n{PRIMITIVE_SHADER_PRELUDE}\n{source}"),
        );
    }
    validate(
        "Fret Vello resolve",
        include_str!("../shaders/vello_resolve.wgsl"),
    );
}

pub(super) fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    label: &str,
    target: PassTargetKey,
    vertex_entry: &str,
    (fragment_entry, blend): (&str, Option<wgpu::BlendState>),
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(vertex_entry),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            cull_mode: target.cull_mode(),
            ..Default::default()
        },
        depth_stencil: target.depth_stencil(),
        multisample: wgpu::MultisampleState {
            count: target.sample_count(),
            ..Default::default()
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fragment_entry),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: target.color_format(),
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}
