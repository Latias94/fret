#![cfg(not(target_arch = "wasm32"))]
#![forbid(unsafe_code)]

use fret_core::{
    NodeKind, NodeStyle, UiTree, UiValue,
    behaviors::{Curve, MaterialParam, MotionProperty, TransitionSpec},
    paint::{PaintCache, extract_draw_list},
    text::TextLayoutCache,
};
use fret_render::{
    DrawCmd, DrawList, MaterialId, Rect, ShaderComposer, ShaderFeatureFlags, ShaderModuleSource,
};

const SHARED: &str = r"
import fret::prelude;
fn inner_glow(uv: vec2<f32>) -> f32 { return 1.0 - smoothstep(0.0, 0.7, length(uv - 0.5)); }
fn modulate(uv: vec2<f32>, progress: f32, tint: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(tint.rgb, tint.a * mix(0.25, inner_glow(uv), progress));
}
";

#[test]
fn frame_prelude_links_with_a_builtin_primitive_module() {
    const PRIMITIVE: &str = r"
import fret::frame;
import builtin::tone::{shade};
@fragment fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
    return fret_dither_sdr(shade(input.unit), input.position.xy);
}
";
    const TONE: &str = r"
import fret::frame;
fn shade(uv: vec2<f32>) -> vec4<f32> { return fret_target_color(vec4<f32>(uv, 0.25, 1.0)); }
";
    let sources = [
        ShaderModuleSource::new("builtin::primitive", PRIMITIVE),
        ShaderModuleSource::new("builtin::tone", TONE),
    ];
    let composed = ShaderComposer::new(&sources)
        .compose("builtin::primitive", ShaderFeatureFlags::default())
        .unwrap();
    assert_eq!(composed.matches("var<uniform> fret_globals").count(), 1);
    assert!(composed.contains("primitive_aux_start:"));
    assert!(!composed.contains("struct FretMaterialInstance"));
    let (device, _) = wgpu::Device::noop(&wgpu::DeviceDescriptor::default());
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let _shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("modular frame ABI"),
        source: wgpu::ShaderSource::Wgsl(composed.into()),
    });
    if let Some(error) = pollster::block_on(scope.pop()) {
        panic!("frame ABI: {error}");
    }
}

#[test]
fn five_composed_materials_compile_and_sample_continuous_payloads() {
    let (device, _) = wgpu::Device::noop(&wgpu::DeviceDescriptor::default());
    let cases = [
        (
            "glow",
            "return vec4<f32>(tint.rgb, tint.a * inner_glow(uv) * phase);",
        ),
        (
            "radial_cooldown_sweep",
            "let angle = atan2(uv.y - 0.5, uv.x - 0.5) * 0.15915494 + 0.5;
             return vec4<f32>(tint.rgb, tint.a * (1.0 - smoothstep(phase, phase + 0.02, angle)));",
        ),
        (
            "frosted_glass",
            "let step = vec2<f32>(0.015 * phase, 0.0);
             let scene = (textureSampleLevel(scene_color, scene_sampler, uv - step, 0.0).rgb
                 + textureSampleLevel(scene_color, scene_sampler, uv + step, 0.0).rgb
                 + textureSampleLevel(scene_color, scene_sampler, uv, 0.0).rgb) / 3.0;
             return vec4<f32>(mix(scene, tint.rgb, 0.25 + 0.25 * phase), tint.a);",
        ),
        (
            "scanlines",
            "let gain = 0.5 + 0.5 * cos(uv.y * 172.0 + phase * 6.283185);
             return vec4<f32>(tint.rgb * gain, tint.a);",
        ),
        (
            "hud_trail",
            "return vec4<f32>(tint.rgb, tint.a * exp(-8.0 * abs(uv.x - phase)) * inner_glow(uv));",
        ),
    ];
    let entry = r"
import fret::prelude;
import hud::shared::{modulate};
@if(!effects) fn shade(uv: vec2<f32>, phase: f32, tint: vec4<f32>) -> vec4<f32> { return tint; }
@if(effects) { import hud::effect::{shade}; }
@vertex fn vs_main(@builtin(vertex_index) vertex: u32,
                   @builtin(instance_index) instance: u32) -> FretVertex {
    return fret_quad_vertex(vertex, instance, 0.0);
}
@fragment fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
    let item = fret_instances[input.instance];
    let clip = fret_clip_coverage(input, item.clip);
    let phase = fret_material_payload_vec4(item, 0u).x;
    let tint = fret_material_payload_vec4(item, 1u);
    let base = modulate(input.unit, phase, tint);
    return fret_target_color(fret_premultiply(shade(input.unit, phase, base)) * clip * item.opacity);
}
";
    let progress = MaterialParam::from_name("material-param.float.0").unwrap();
    let tint = MaterialParam::from_name("material-param.vec4.16").unwrap();
    let mut tree = UiTree::new();
    let root = tree.spawn(NodeKind::Box, NodeStyle::default());
    tree.node_mut(root)
        .unwrap()
        .set_bounds(Rect::new(0.0, 0.0, 100.0, 32.0))
        .unwrap();
    for (index, (label, body)) in cases.into_iter().enumerate() {
        let glass_bindings = if label == "frosted_glass" {
            "@group(1) @binding(0) var scene_color: texture_2d<f32>;
             @group(1) @binding(1) var scene_sampler: sampler;"
        } else {
            ""
        };
        let effect = format!(
            "import hud::shared::{{inner_glow}};
             {glass_bindings}
             fn shade(uv: vec2<f32>, phase: f32, tint: vec4<f32>) -> vec4<f32> {{ {body} }}"
        );
        let modules = [
            ShaderModuleSource::new("hud::main", entry),
            ShaderModuleSource::new("hud::shared", SHARED),
            ShaderModuleSource::new("hud::effect", &effect),
        ];
        for features in [
            ShaderFeatureFlags::new(&["effects"]),
            ShaderFeatureFlags::default(),
        ] {
            let wgsl = ShaderComposer::new(&modules)
                .compose("hud::main", features)
                .unwrap();
            let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let _shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(wgsl.into()),
            });
            if let Some(error) = pollster::block_on(scope.pop()) {
                panic!("{label}: {error}");
            }
        }
        let node = tree
            .spawn_child(
                root,
                NodeKind::custom(MaterialId(index as u32 + 1)),
                NodeStyle::default(),
            )
            .unwrap();
        tree.node_mut(node)
            .unwrap()
            .set_bounds(Rect::new((index * 20) as f32, 0.0, 20.0, 32.0))
            .unwrap();
        tree.set_material_parameter(node, tint, &UiValue::Vec4([0.0, 0.25, 0.5, 1.0]));
        tree.set_transitions(
            node,
            &[progress, tint].map(|channel| {
                (
                    MotionProperty::MaterialParam(channel),
                    TransitionSpec {
                        duration: 1.0,
                        curve: Curve::Linear,
                    },
                )
            }),
        );
        assert!(tree.set_material_parameter(node, progress, &UiValue::F64(1.0)));
        assert!(tree.set_material_parameter(node, tint, &UiValue::Vec4([1.0, 0.75, 0.25, 0.5])));
    }
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let mut list = DrawList::new();
    for frame in 0..=128 {
        let sample = frame as f32 / 128.0;
        extract_draw_list(&tree, root, &mut text, &mut cache, 1.0, &mut list);
        let mut seen = [false; 5];
        for cmd in list.commands() {
            if let DrawCmd::CustomMaterial {
                material, payload, ..
            } = cmd
            {
                let painted = &mut seen[(material.0 - 1) as usize];
                assert!(!*painted, "material {} painted twice", material.0);
                *painted = true;
                let bytes = list.material_payload(*payload).unwrap();
                for (offset, expected) in [
                    (0, sample),
                    (16, sample),
                    (20, 0.25 + 0.5 * sample),
                    (24, 0.5 - 0.25 * sample),
                    (28, 1.0 - 0.5 * sample),
                ] {
                    let value = f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
                    assert!(value.is_finite() && (value - expected).abs() < 1e-6);
                }
            }
        }
        assert_eq!(seen, [true; 5]);
        let _ = tree.tick_animations(1.0 / 128.0);
    }
}
