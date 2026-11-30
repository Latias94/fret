// Fret supplies QUAD_SHADER_PRELUDE. Each storage record holds a direction, travel, and radius.
@group(2) @binding(0) var<storage, read> particles: array<vec4<f32>>;

const CORNERS: array<vec2<f32>, 6> = array(
    vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(-1.0, 1.0),
    vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
);

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> QuadVertex {
    let item = instances[instance];
    let particle = particles[vertex / 6u];
    let age = clamp(item.params[0].x, 0.0, 1.0);
    let unit = CORNERS[vertex % 6u];
    let center = item.bounds.xy + item.bounds.zw * 0.5;
    let point = center + particle.xy * (3.0 + age * particle.z) + unit * particle.w;
    let surface = globals.local_transform * vec4<f32>(point, 0.0, 1.0);
    return QuadVertex(globals.view_proj * surface, point, unit, surface, instance);
}

@fragment
fn fs_main(input: QuadVertex) -> @location(0) vec4<f32> {
    let item = instances[input.instance];
    let clip = clip_coverage(input, item);
    if clip == 0.0 { discard; }
    let life = 1.0 - clamp(item.params[0].x, 0.0, 1.0);
    let falloff = max(0.0, 1.0 - dot(input.unit, input.unit));
    let alpha = falloff * falloff * life * item.params[4].y * clip;
    return target_color(premultiply(vec4<f32>(item.params[1].rgb, alpha)));
}
