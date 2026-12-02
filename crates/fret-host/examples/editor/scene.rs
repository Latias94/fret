use std::{f32::consts::TAU, mem::size_of};

use fret_core::input::{CursorIcon, PointerCapture};
use fret_core::{InputEvent, InputResponse, NodeId, PointerButton, PointerId, UiTree};
use fret_render::{AlphaMode, ColorTransfer, MaterialId, QUAD_SHADER_PRELUDE, TextureId};
use fret_wgpu::{ExternalTextureDesc, MaterialDesc, PassTargetKey, WgpuUiRenderer};
use fret_widgets::TargetId;

use super::model::{GROUP_SIZE, SceneObject};

pub(super) const TEXTURE: TextureId = TextureId(1);
pub(super) const EXTENT: [u32; 2] = [768, 512];
pub(super) const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const UNIFORM_SIZE: usize = (GROUP_SIZE * 3 + 1) * size_of::<[f32; 4]>();

pub(super) struct Camera {
    pub yaw: f32,
    pub snap: bool,
    pitch: f32,
    distance: f32,
    drag: Option<PointerId>,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: 0.65,
            snap: false,
            pitch: 0.49,
            distance: 10.0,
            drag: None,
        }
    }
}

impl Camera {
    pub fn input(
        &mut self,
        tree: &mut UiTree,
        viewport: NodeId,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
    ) -> bool {
        let hit = response
            .viewport_hit
            .is_some_and(|(node, _)| node == viewport);
        if self.drag.is_some_and(|pointer| {
            tree.pointer_capture(pointer)
                .is_none_or(|capture| capture.target != viewport)
        }) {
            self.drag = None;
        }
        if let Some(event @ (InputEvent::Wheel { .. } | InputEvent::TrackpadScroll { .. })) = event
        {
            let Some([_, dy]) = event.scroll_delta().filter(|&[_, dy]| hit && dy != 0.0) else {
                return false;
            };
            let distance = (self.distance * (dy * 0.0018).exp()).clamp(4.5, 18.0);
            let changed = distance != self.distance;
            self.distance = distance;
            response.consumed = true;
            return changed;
        }
        let changed = match event {
            Some(InputEvent::PointerDown {
                id,
                button: PointerButton::Primary,
                ..
            }) if hit && self.drag.is_none() => {
                if tree.capture_pointer(PointerCapture {
                    id: *id,
                    target: viewport,
                    button: PointerButton::Primary,
                    pointer_lock: false,
                    cancel_on_escape: true,
                }) {
                    self.drag = Some(*id);
                }
                false
            }
            Some(InputEvent::PointerMove {
                id,
                delta: [dx, dy],
                ..
            }) if self.drag == Some(*id) && dx.is_finite() && dy.is_finite() => {
                self.orbit(*dx, *dy);
                *dx != 0.0 || *dy != 0.0
            }
            _ => false,
        };
        if self.drag.is_some() || hit {
            response.consumed = true;
        }
        if let Ok(mut viewport) = tree.node_mut(viewport) {
            let _ = viewport.set_cursor(Some(if self.drag.is_some() {
                CursorIcon::Grabbing
            } else {
                CursorIcon::Grab
            }));
        }
        changed
    }

    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.yaw = (self.yaw - dx * 0.008).rem_euclid(TAU);
        self.pitch = (self.pitch + dy * 0.006).clamp(0.12, 1.35);
    }
}

#[cfg(test)]
#[test]
fn editor_camera_zooms_for_wheel_and_precise_trackpad_input_over_its_viewport() {
    use fret_core::input::{PointerPhase, ScrollPhase};
    use fret_core::{NodeKind, NodeStyle};

    let mut tree = UiTree::new();
    let viewport = tree.spawn(NodeKind::Box, NodeStyle::default());
    let mut camera = Camera::default();
    let mut scroll = |phase: PointerPhase, hit: bool| {
        let event = phase.at(PointerId::Mouse, [8.0, 5.0]);
        let mut response = InputResponse {
            viewport_hit: hit.then_some((viewport, [8.0, 5.0])),
            ..Default::default()
        };
        let changed = camera.input(&mut tree, viewport, Some(&event), &mut response);
        (camera.distance, changed, response.consumed)
    };
    let wheel = PointerPhase::Wheel([0.0, 40.0], Default::default());
    let trackpad = |dy, phase| PointerPhase::TrackpadScroll([0.0, dy], Default::default(), phase);
    assert_eq!(scroll(wheel, false), (10.0, false, false));
    let (zoomed_out, changed, consumed) = scroll(wheel, true);
    assert!(zoomed_out > 10.0 && changed && consumed);
    let (zoomed_in, changed, consumed) = scroll(trackpad(-40.0, ScrollPhase::Moved), true);
    assert!((zoomed_in - 10.0).abs() < 0.0001 && changed && consumed);
    assert_eq!(
        scroll(trackpad(0.0, ScrollPhase::Ended), true),
        (zoomed_in, false, false)
    );
    assert_eq!(
        scroll(trackpad(40.0, ScrollPhase::Cancelled), true),
        (zoomed_in, false, false)
    );
}

pub(super) struct SceneGpu {
    pipeline: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    binding: wgpu::BindGroup,
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
}

impl SceneGpu {
    pub fn new(device: &wgpu::Device, renderer: &mut WgpuUiRenderer) -> Self {
        let color = texture(
            device,
            "Editor scene color",
            EXTENT,
            COLOR_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let descriptor = ExternalTextureDesc::from_texture(
            color,
            ColorTransfer::Linear,
            AlphaMode::Straight,
            fret_wgpu::TextureSamplerDesc::LINEAR,
        );
        let view = descriptor.view.clone();
        renderer.register_external_texture(TEXTURE, descriptor);
        let depth = texture(
            device,
            "Editor scene depth",
            EXTENT,
            DEPTH_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        )
        .create_view(&Default::default());
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Editor scene"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Editor scene"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(COLOR_FORMAT.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Editor scene uniforms"),
            size: UNIFORM_SIZE as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Editor scene uniforms"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });
        Self {
            pipeline,
            uniform,
            binding,
            color: view,
            depth,
        }
    }

    pub fn draw(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        camera: &Camera,
        objects: &[SceneObject],
        active: usize,
        selected: &[TargetId],
    ) {
        let aspect = EXTENT[0] as f32 / EXTENT[1] as f32;
        let yaw = if camera.snap {
            const STEP: f32 = TAU / 24.0;
            (camera.yaw / STEP).round() * STEP
        } else {
            camera.yaw
        };
        let camera = [yaw, camera.pitch, camera.distance, aspect];
        let first = active / GROUP_SIZE * GROUP_SIZE;
        let objects = objects[first..first + GROUP_SIZE]
            .iter()
            .flat_map(|object| {
                let [x, y, z] = object.position;
                let selected = selected
                    .binary_search_by_key(&(object.id as u64), |id| id.0)
                    .is_ok();
                [
                    [x, y, z, object.size as f32],
                    object.tint.to_array(),
                    [
                        f32::from(object.visible && object.alive),
                        f32::from(selected),
                        0.0,
                        0.0,
                    ],
                ]
            });
        let mut data = [0; UNIFORM_SIZE];
        let uniforms = std::iter::once(camera).chain(objects).flatten();
        for (bytes, value) in data
            .as_chunks_mut::<{ size_of::<f32>() }>()
            .0
            .iter_mut()
            .zip(uniforms)
        {
            bytes.copy_from_slice(&value.to_le_bytes());
        }
        queue.write_buffer(&self.uniform, 0, &data);

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Editor scene pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.color,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.009,
                        g: 0.015,
                        b: 0.022,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.binding, &[]);
        pass.draw(0..6, 0..1);
        pass.draw(0..36, 1..GROUP_SIZE as u32 + 1);
    }
}

pub(super) fn texture(
    device: &wgpu::Device,
    label: &str,
    [width, height]: [u32; 2],
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

pub(super) const SV_MATERIAL: &str = "@fret-ui/studio/color-picker-sv";

pub(super) fn register_color_material(
    device: &wgpu::Device,
    renderer: &mut WgpuUiRenderer,
) -> MaterialId {
    if let Some(id) = renderer.material_id(SV_MATERIAL) {
        return id;
    }
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(SV_MATERIAL),
        source: wgpu::ShaderSource::Wgsl(format!("{QUAD_SHADER_PRELUDE}\n{COLOR_SHADER}").into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(SV_MATERIAL),
        bind_group_layouts: &[Some(renderer.material_layout())],
        immediate_size: 0,
    });
    let mut id = MaterialId(0);
    // Native windows prefer an sRGB surface. The unorm formats cover the host's fallback.
    for format in [
        wgpu::TextureFormat::Bgra8UnormSrgb,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Rgba8Unorm,
    ] {
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(SV_MATERIAL),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        id = renderer.register_material(
            SV_MATERIAL,
            MaterialDesc {
                target: PassTargetKey::new(format),
                pipeline,
                shader_clipped: true,
                batchable: true,
                extra_layouts: [None; 3],
            },
        );
    }
    id
}

const COLOR_SHADER: &str = r"
@vertex fn vs(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> FretVertex {
    return fret_quad_vertex(v, i, 0.0);
}

fn hue_srgb(hue: f32) -> vec3f {
    let sector = fract(hue + vec3f(0.0, 2.0 / 3.0, 1.0 / 3.0)) * 6.0;
    return clamp(abs(sector - 3.0) - 1.0, vec3f(0.0), vec3f(1.0));
}

@fragment fn fs(input: FretVertex) -> @location(0) vec4f {
    let item = fret_instances[input.instance];
    let coverage = fret_clip_coverage(input, item.clip) * fret_material_opacity(item);
    let params = fret_material_payload_vec4(item, 0u);
    let uv = clamp(input.unit, vec2f(0.0), vec2f(1.0));
    var srgb = (1.0 - uv.y) * mix(vec3f(1.0), hue_srgb(params.x / 360.0), uv.x);
    if params.y == 1.0 {
        srgb = hue_srgb(uv.x);
    }
    // Round half-bytes up as in the hex model, allowing a small raster interpolation error.
    let linear = fret_srgb_to_linear(floor(srgb * 255.0 + 0.501) / 255.0);
    return fret_target_color(vec4f(linear * coverage, coverage));
}
";

#[test]
fn studio_material_wgsl_validates_without_a_gpu() {
    use wgpu::naga::{front::wgsl, valid};

    let source = format!("{QUAD_SHADER_PRELUDE}\n{COLOR_SHADER}");
    let module = wgsl::parse_str(&source)
        .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
    valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::empty())
        .validate(&module)
        .expect("Studio color plane shader");
}

const SHADER: &str = r"
struct Object {
    transform: vec4f,
    tint: vec4f,
    flags: vec4f,
}
struct Scene {
    camera: vec4<f32>,
    objects: array<Object, 10>,
}
@group(0) @binding(0) var<uniform> scene: Scene;

const POINTS = array(
    vec3f(-1,-1,-1), vec3f(1,-1,-1), vec3f(1,1,-1), vec3f(-1,1,-1),
    vec3f(-1,-1,1), vec3f(1,-1,1), vec3f(1,1,1), vec3f(-1,1,1));
const TRIANGLES = array(
    0u,2u,1u,0u,3u,2u, 4u,5u,6u,4u,6u,7u, 0u,4u,7u,0u,7u,3u,
    1u,2u,6u,1u,6u,5u, 3u,7u,6u,3u,6u,2u, 0u,1u,5u,0u,5u,4u);
const NORMALS = array(
    vec3f(0,0,-1), vec3f(0,0,1), vec3f(-1,0,0), vec3f(1,0,0), vec3f(0,1,0), vec3f(0,-1,0));
const PALETTE = array(vec3f(0.18,0.39,0.56), vec3f(0.18,0.42,0.36), vec3f(0.49,0.30,0.12));
const FLOOR = array(vec2f(-18,-18), vec2f(18,-18), vec2f(18,18), vec2f(-18,-18), vec2f(18,18), vec2f(-18,18));

struct Vertex {
    @builtin(position) position: vec4f,
    @location(0) world: vec3f,
    @location(1) color: vec3f,
    @location(2) @interpolate(flat) floor: u32,
}

fn project(world: vec3f) -> vec4f {
    let camera = scene.camera;
    let orbit = vec3f(sin(camera.x) * cos(camera.y), sin(camera.y), cos(camera.x) * cos(camera.y));
    let forward = -orbit;
    let right = normalize(cross(forward, vec3f(0,1,0)));
    let up = cross(right, forward);
    let relative = world - vec3f(0,0.4,0) - orbit * camera.z;
    let depth = dot(relative, forward);
    let focal = 2.25;
    let near = 0.1;
    let far = 60.0;
    return vec4f(dot(relative, right) * focal / camera.w, dot(relative, up) * focal,
        (depth - near) * far / (far - near), depth);
}

@vertex fn vs(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> Vertex {
    if instance == 0u {
        let world = vec3f(FLOOR[vertex].x, -0.03, FLOOR[vertex].y);
        return Vertex(project(world), world, vec3f(0.0), 1u);
    }
    let i = instance - 1u;
    let object = scene.objects[i];
    if object.flags.x == 0.0 {
        return Vertex(vec4f(3,3,1,1), vec3f(0.0), vec3f(0.0), 0u);
    }
    let point = (POINTS[TRIANGLES[vertex]] + vec3f(0,1,0)) * object.transform.w * 0.5;
    let ring = f32(i) * 0.6981317;
    let radius = select(2.4 + 0.35 * f32(i % 2u), 0.0, i == 0u);
    let world = point + vec3f(sin(ring) * radius, 0, cos(ring) * radius) + object.transform.xyz;
    let tinted = mix(PALETTE[i % 3u], object.tint.rgb, object.tint.a * 0.5);
    let base = mix(tinted, vec3f(0.20,0.75,0.52), object.flags.y * 0.8);
    let light = 0.40 + 0.60 * max(0.0, dot(NORMALS[vertex / 6u], normalize(vec3f(0.25,0.9,0.45))));
    return Vertex(project(world), world, base * light * (0.84 + 0.14 * point.y), 0u);
}

@fragment fn fs(vertex: Vertex) -> @location(0) vec4f {
    let p = vertex.world.xz;
    let width = max(fwidth(p), vec2f(0.001));
    if vertex.floor == 0u {
        return vec4f(vertex.color, 1.0);
    }
    let offset = abs(fract(p + 0.5) - 0.5) / width;
    let grid = 1.0 - min(min(offset.x, offset.y), 1.0);
    let fade = 1.0 - smoothstep(3.5, 15.0, length(p));
    let base = vec3f(0.009,0.015,0.022);
    return vec4f(base + fade * (vec3f(0.014,0.021,0.027) + grid * vec3f(0.034,0.049,0.060)), 1.0);
}
";
