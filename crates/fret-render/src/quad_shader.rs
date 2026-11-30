/// Bindings and procedural quad helpers for custom WGSL materials.
/// `params[0..4]` holds the payload bytes, `params[4].x` its length in bytes,
/// and `params[4].y` the effective opacity. Pass linear premultiplied output to `target_color`
/// for HDR white scaling and per-target encoding.
pub const QUAD_SHADER_PRELUDE: &str = r"
struct Globals {
    view_proj: mat4x4<f32>,
    viewport_size: vec2<f32>,
    scale_factor: f32,
    // 0 is linear, 1 is hardware sRGB, and 2 is software sRGB.
    target_encoding: u32,
    gamma: f32,
    contrast: f32,
    hdr_white_scale: f32,
    padding: f32,
    local_transform: mat4x4<f32>,
}
struct QuadInstance {
    bounds: vec4<f32>,
    clip_rect: vec4<f32>,
    params: array<vec4<f32>, 5>,
}
struct QuadVertex {
    @builtin(position) position: vec4<f32>,
    @location(0) point: vec2<f32>,
    @location(1) unit: vec2<f32>,
    @location(2) surface_position: vec3<f32>,
    @location(3) @interpolate(flat) instance: u32,
}
@group(0) @binding(0) var<uniform> globals: Globals;
@group(1) @binding(0) var<storage, read> instances: array<QuadInstance>;

fn quad_vertex(vertex: u32, instance: u32, padding: f32) -> QuadVertex {
    let bounds = instances[instance].bounds;
    let unit = vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u));
    let point = bounds.xy - padding + unit * (bounds.zw + 2.0 * padding);
    let surface = globals.local_transform * vec4<f32>(point, 0.0, 1.0);
    return QuadVertex(globals.view_proj * surface, point, unit, surface.xyw, instance);
}

fn outside_clip(in_vertex: QuadVertex, rect: vec4<f32>) -> bool {
    let point = in_vertex.surface_position.xy / in_vertex.surface_position.z;
    return any(point < rect.xy) || any(point >= rect.zw);
}

fn premultiply(color: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(color.rgb * color.a, color.a);
}

fn target_color(color: vec4<f32>) -> vec4<f32> {
    let rgb = color.rgb * globals.hdr_white_scale;
    if globals.target_encoding == 2u {
        if color.a <= 0.0 { return vec4<f32>(0.0); }
        let straight = clamp(rgb / color.a, vec3<f32>(0.0), vec3<f32>(1.0));
        let cutoff = vec3<f32>(0.0031308);
        let srgb = select(1.055 * pow(max(straight, cutoff), vec3<f32>(1.0 / 2.4)) - 0.055,
                          12.92 * straight, straight <= cutoff);
        return vec4<f32>(srgb * color.a, color.a);
    }
    return vec4<f32>(rgb, color.a);
}

fn srgb_to_linear(rgb: vec3<f32>) -> vec3<f32> {
    let base = max((rgb + 0.055) / 1.055, vec3<f32>(0.04045 / 12.92));
    return select(pow(base, vec3<f32>(2.4)), rgb / 12.92, rgb <= vec3<f32>(0.04045));
}

fn sampled_color(texel: vec4<f32>, tint: vec4<f32>, flags: u32) -> vec4<f32> {
    let associated = (flags & 1u) != 0u;
    var rgb = texel.rgb;
    if (flags & 2u) != 0u {
        if associated {
            if texel.a > 0.0 {
                rgb = srgb_to_linear(min(rgb / texel.a, vec3<f32>(1.0))) * texel.a;
            } else {
                rgb = vec3<f32>(0.0);
            }
        } else {
            rgb = srgb_to_linear(rgb);
        }
    }
    let weight = tint.a * select(texel.a, 1.0, associated);
    return target_color(vec4<f32>(rgb * tint.rgb * weight, texel.a * tint.a));
}
";
