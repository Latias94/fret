//! Built-in pipeline creation and layer blend states.

use super::{
    PassTargetKey, WgpuUiRenderer,
    indexed_paint::{IndexedPaint, PaintLayout},
    primitive_shader::PRIMITIVE_SHADER_PRELUDE,
};
use fret_render::glyph::{GLYPH_MATH_WGSL, glyph_mask_wgsl};
use fret_render::{BlendMode, FRAME_SHADER_PRELUDE};
use std::sync::OnceLock;

#[derive(Debug)]
pub(super) struct PipelineSet {
    pub(super) simple_quad: wgpu::RenderPipeline,
    pub(super) quad: wgpu::RenderPipeline,
    pub(super) sprite: wgpu::RenderPipeline,
    pub(super) glyph: wgpu::RenderPipeline,
    pub(super) distance_glyph: OnceLock<wgpu::RenderPipeline>,
    pub(super) external: wgpu::RenderPipeline,
    paint: [OnceLock<wgpu::RenderPipeline>; 2],
}

impl PipelineSet {
    pub(super) fn paint(
        &self,
        renderer: &WgpuUiRenderer,
        target: PassTargetKey,
        kind: IndexedPaint,
    ) -> &wgpu::RenderPipeline {
        self.paint[kind as usize].get_or_init(|| {
            let layout = renderer.shaders.paint_layout(renderer, kind);
            let (module_index, label, entry) = match kind {
                IndexedPaint::Gradient => (0, "Fret indexed gradient", "fs_gradient"),
                IndexedPaint::BgImage => (1, "Fret indexed background image", "fs_bg_image"),
            };
            pipeline(
                &renderer.device,
                &layout.pipeline,
                &renderer.shaders.shaders[module_index].0,
                label,
                target,
                "vs_main",
                (
                    entry,
                    Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    false,
                ),
            )
        })
    }
}

const COLOR_MATRIX_CONSTANTS: &[(&str, f64)] = &[("FRET_COLOR_MATRIX", 1.0)];

#[derive(Debug)]
pub(super) struct LayerBlendPipelines {
    pub(super) first: wgpu::RenderPipeline,
    pub(super) second: Option<wgpu::RenderPipeline>,
}

#[derive(Debug)]
pub(super) struct BuiltinShaders {
    shaders: [(wgpu::ShaderModule, wgpu::PipelineLayout); 4],
    distance_layout: wgpu::PipelineLayout,
    paint_layouts: [OnceLock<PaintLayout>; 2],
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

    fn source(index: usize) -> String {
        let (_, wgsl) = Self::SOURCES[index];
        let mut source = format!("{FRAME_SHADER_PRELUDE}\n{PRIMITIVE_SHADER_PRELUDE}\n{wgsl}");
        if index == 2 {
            source.push_str(GLYPH_MATH_WGSL);
            source.push_str(&glyph_mask_wgsl());
        }
        source
    }

    pub(super) fn new(
        device: &wgpu::Device,
        frame: &wgpu::BindGroupLayout,
        textures: &wgpu::BindGroupLayout,
        distance: &wgpu::BindGroupLayout,
    ) -> Self {
        let layouts = [Some(frame), Some(textures)];
        let shaders = std::array::from_fn(|index| {
            let (label, _) = Self::SOURCES[index];
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(Self::source(index).into()),
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &layouts[..if index == 0 { 1 } else { 2 }],
                immediate_size: 0,
            });
            (module, layout)
        });
        let distance_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Fret distance glyph layout"),
            bind_group_layouts: &[Some(frame), Some(distance)],
            immediate_size: 0,
        });
        Self {
            shaders,
            distance_layout,
            paint_layouts: Default::default(),
        }
    }

    pub(super) fn pipelines(&self, device: &wgpu::Device, target: PassTargetKey) -> PipelineSet {
        let create = |index: usize, label, entry| {
            let (module, layout) = &self.shaders[index];
            pipeline(
                device,
                layout,
                module,
                label,
                target,
                "vs_main",
                (
                    entry,
                    Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    false,
                ),
            )
        };
        let [quad, sprite, glyph, external] =
            std::array::from_fn(|index| create(index, Self::SOURCES[index].0, "fs_main"));
        PipelineSet {
            simple_quad: create(0, "Fret simple quad", "fs_simple"),
            quad,
            sprite,
            glyph,
            distance_glyph: OnceLock::new(),
            external,
            paint: Default::default(),
        }
    }

    pub(super) fn paint_layout(
        &self,
        renderer: &WgpuUiRenderer,
        kind: IndexedPaint,
    ) -> &PaintLayout {
        self.paint_layouts[kind as usize].get_or_init(|| PaintLayout::new(renderer, kind))
    }

    pub(super) fn distance_glyph_pipeline(
        &self,
        device: &wgpu::Device,
        target: PassTargetKey,
    ) -> wgpu::RenderPipeline {
        pipeline(
            device,
            &self.distance_layout,
            &self.shaders[2].0,
            "Fret distance glyph",
            target,
            "vs_main",
            (
                "fs_distance",
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                false,
            ),
        )
    }

    pub(super) fn external_shader(&self) -> &wgpu::ShaderModule {
        &self.shaders[3].0
    }

    pub(super) fn scene_layer(
        &self,
        device: &wgpu::Device,
        layout: &wgpu::PipelineLayout,
        target: PassTargetKey,
        filtered: bool,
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
                    filtered,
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
        filtered: bool,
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
                (entry, Some(BlendState { color, alpha }), filtered),
            )
        };
        let over_alpha = blend(F::One, F::OneMinusSrcAlpha);
        let (first, second) = match mode {
            BlendMode::SrcOver => (
                create(
                    target,
                    "Fret filtered layer",
                    "fs_main",
                    over_alpha,
                    over_alpha,
                ),
                None,
            ),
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
            BlendMode::Darken | BlendMode::Lighten | BlendMode::Subtract | BlendMode::DstIn => {
                let state = fixed_layer_blend(mode).expect("fixed-function layer mode");
                (
                    create(
                        if mode == BlendMode::DstIn {
                            target.with_read_only_depth_stencil()
                        } else {
                            target
                        },
                        "Fret fixed-function layer blend",
                        match mode {
                            BlendMode::Darken => "fs_darken",
                            BlendMode::DstIn => "fs_dst_in",
                            _ => "fs_main",
                        },
                        state.color,
                        state.alpha,
                    ),
                    None,
                )
            }
        };
        LayerBlendPipelines { first, second }
    }
}

impl WgpuUiRenderer {
    pub(super) fn ensure_layer_blend(
        &mut self,
        target: PassTargetKey,
        mode: BlendMode,
        filtered: bool,
    ) {
        self.layer_pipelines
            .entry((target, mode, filtered))
            .or_insert_with(|| {
                self.shaders
                    .layer_blend(&self.device, target, mode, filtered)
            });
    }
}

fn fixed_layer_blend(mode: BlendMode) -> Option<wgpu::BlendState> {
    use wgpu::{BlendComponent, BlendFactor as Factor, BlendOperation as Operation};

    let component = |src_factor, dst_factor, operation| BlendComponent {
        src_factor,
        dst_factor,
        operation,
    };
    let (color, alpha) = match mode {
        BlendMode::Darken | BlendMode::Lighten => (
            component(
                Factor::One,
                Factor::One,
                if mode == BlendMode::Darken {
                    Operation::Min
                } else {
                    Operation::Max
                },
            ),
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING.alpha,
        ),
        BlendMode::Subtract => (
            component(Factor::One, Factor::One, Operation::ReverseSubtract),
            component(Factor::Zero, Factor::One, Operation::Add),
        ),
        BlendMode::DstIn => {
            let weight = component(Factor::Zero, Factor::SrcAlpha, Operation::Add);
            (weight, weight)
        }
        _ => return None,
    };
    Some(wgpu::BlendState { color, alpha })
}

#[cfg(test)]
#[test]
fn w2a_layer_blends_match_fixed_function_contract() {
    use wgpu::{BlendFactor as Factor, BlendOperation as Operation};

    let darken = fixed_layer_blend(BlendMode::Darken).unwrap();
    let lighten = fixed_layer_blend(BlendMode::Lighten).unwrap();
    for (blend, operation) in [(darken, Operation::Min), (lighten, Operation::Max)] {
        assert_eq!(blend.color.operation, operation);
        assert_eq!(blend.color.src_factor, Factor::One);
        assert_eq!(blend.color.dst_factor, Factor::One);
        assert_eq!(
            blend.alpha,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING.alpha
        );
    }
    let subtract = fixed_layer_blend(BlendMode::Subtract).unwrap();
    assert_eq!(subtract.color.operation, Operation::ReverseSubtract);
    assert_eq!(subtract.color.src_factor, Factor::One);
    assert_eq!(subtract.color.dst_factor, Factor::One);
    assert_eq!(subtract.alpha.src_factor, Factor::Zero);
    assert_eq!(subtract.alpha.dst_factor, Factor::One);
    let mask = fixed_layer_blend(BlendMode::DstIn).unwrap();
    assert_eq!(mask.color, mask.alpha);
    assert_eq!(mask.color.operation, Operation::Add);
    assert_eq!(mask.color.src_factor, Factor::Zero);
    assert_eq!(mask.color.dst_factor, Factor::SrcAlpha);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn shaders_validate_with_default_naga_capabilities() {
    use wgpu::naga::{
        AddressSpace, ShaderStage, StorageAccess, TypeInner,
        back::pipeline_constants::process_overrides,
        front::wgsl,
        valid::{Capabilities, ValidationFlags, Validator},
    };

    let validate = |name: &str, source: &str| {
        let module = wgsl::parse_str(source)
            .unwrap_or_else(|err| panic!("{name}\n{}", err.emit_to_string(source)));
        let info = Validator::new(ValidationFlags::all(), Capabilities::default())
            .validate(&module)
            .unwrap_or_else(|err| panic!("{name}\n{}", err.emit_to_string(source)));
        (module, info)
    };
    validate(
        "QUAD_SHADER_PRELUDE",
        &format!(
            "{}\n{}",
            fret_render::QUAD_SHADER_PRELUDE,
            r"
@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> FretVertex {
    return fret_quad_vertex(vertex, instance, 0.0);
}
@fragment
fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
    let item = fret_instances[input.instance];
    return vec4<f32>(fret_clip_coverage(input, item.clip) * fret_material_opacity(item));
}
"
        ),
    );
    for (index, (name, _)) in BuiltinShaders::SOURCES.into_iter().enumerate() {
        let (module, info) = validate(name, &BuiltinShaders::source(index));
        if index == 0 {
            assert!(module.entry_points.iter().any(|point| {
                point.stage == ShaderStage::Fragment && point.name == "fs_simple"
            }));
        }
        let paint = match index {
            0 => Some((
                "gradients",
                "fs_gradient",
                1,
                size_of::<fret_render::GpuGradientPayload>(),
                [0, 4, 8, 16, 144],
            )),
            1 => Some((
                "bg_images",
                "fs_bg_image",
                2,
                size_of::<fret_render::GpuBgImagePayload>(),
                [0, 4, 8, 16, 32],
            )),
            _ => None,
        };
        if let Some((storage, entry, group, row_size, offsets)) = paint {
            let (handle, data) = module
                .global_variables
                .iter()
                .find(|(_, data)| data.name.as_deref() == Some(storage))
                .unwrap();
            assert_eq!(
                data.space,
                AddressSpace::Storage {
                    access: StorageAccess::LOAD
                }
            );
            let binding = data.binding.unwrap();
            assert_eq!((binding.group, binding.binding), (group, 0));
            let TypeInner::Array { base, stride, .. } = module.types[data.ty].inner else {
                panic!("{storage} must be a storage array");
            };
            let TypeInner::Struct { ref members, span } = module.types[base].inner else {
                panic!("{storage} must contain structured rows");
            };
            assert_eq!((stride, span), (row_size as u32, row_size as u32));
            assert!(members.iter().map(|member| member.offset).eq(offsets));
            let used_by = module
                .entry_points
                .iter()
                .enumerate()
                .filter(|(index, _)| !info.get_entry_point(*index)[handle].is_empty())
                .map(|(_, point)| (point.stage, point.name.as_str()));
            assert!(used_by.eq([(ShaderStage::Fragment, entry)]));
        }
        if index == 3 {
            let constants = COLOR_MATRIX_CONSTANTS
                .iter()
                .map(|&(name, value)| (name.to_owned(), value))
                .collect();
            for entry in [
                "fs_main",
                "fs_darken",
                "fs_dst_in",
                "fs_scene_dst_in_underlay",
                "fs_scene_mask",
                "fs_scene_source",
                "fs_screen_mask",
                "fs_multiply_mask",
            ] {
                assert!(
                    module
                        .entry_points
                        .iter()
                        .any(|point| point.stage == ShaderStage::Fragment && point.name == entry)
                );
                for constants in [&Default::default(), &constants] {
                    process_overrides(
                        &module,
                        &info,
                        Some((ShaderStage::Fragment, entry)),
                        constants,
                    )
                    .unwrap_or_else(|err| panic!("{name} {entry}: {err}"));
                }
            }
        }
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
    (fragment_entry, blend, filtered): (&str, Option<wgpu::BlendState>, bool),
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
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: if filtered {
                    COLOR_MATRIX_CONSTANTS
                } else {
                    &[]
                },
                ..Default::default()
            },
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
