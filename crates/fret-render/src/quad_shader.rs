/// Bindings and procedural quad helpers for custom WGSL materials.
/// `params[0..4]` holds the payload bytes, `params[4].x` its length in bytes,
/// and `params[4].y` the effective opacity. Call `clip_coverage(input, item)` before divergent
/// fragment control flow and multiply the premultiplied output by the resulting coverage.
/// Pass linear premultiplied output to `target_color` for HDR white scaling and target encoding.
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
    // Apply display-space glyph weighting when blending into a linear attachment.
    glyph_display_srgb: u32,
    attachment_size: vec2<f32>,
    local_transform: mat4x4<f32>,
}
struct QuadInstance {
    bounds: vec4<f32>,
    clip_rect: vec4<f32>,
    params: array<vec4<f32>, 5>,
    auxiliary: vec4<u32>,
}
struct QuadVertex {
    @builtin(position) position: vec4<f32>,
    @location(0) point: vec2<f32>,
    @location(1) unit: vec2<f32>,
    @location(2) surface_position: vec4<f32>,
    @location(3) @interpolate(flat) instance: u32,
}
@group(0) @binding(0) var<uniform> globals: Globals;
@group(1) @binding(0) var<storage, read> instances: array<QuadInstance>;

fn quad_vertex(vertex: u32, instance: u32, padding: f32) -> QuadVertex {
    let bounds = instances[instance].bounds;
    let unit = vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u));
    let point = bounds.xy - padding + unit * (bounds.zw + 2.0 * padding);
    let surface = globals.local_transform * vec4<f32>(point, 0.0, 1.0);
    return QuadVertex(globals.view_proj * surface, point, unit, surface, instance);
}

fn outside_clip(in_vertex: QuadVertex, rect: vec4<f32>) -> bool {
    let surface = in_vertex.surface_position;
    if surface.w <= 0.0 { return true; }
    let point = surface.xy / surface.w;
    return any(point < rect.xy) || any(point >= rect.zw);
}

fn clip_local(shape: QuadInstance, position: vec4<f32>) -> vec3<f32> {
    return vec3<f32>(dot(shape.params[0], position), dot(shape.params[1], position),
                     dot(shape.params[2], position));
}

fn clip_distance(shape: QuadInstance, local: vec3<f32>) -> f32 {
    // Scaling the SDF by w preserves its zero contour without dividing at the horizon.
    let w = max(local.z, 0.0);
    let half_size = (shape.bounds.zw * 0.5) * w;
    let p = local.xy - shape.bounds.xy * w - half_size;
    let r = shape.params[3];
    let corner = select(select(r.x, r.y, p.x >= 0.0), select(r.w, r.z, p.x >= 0.0), p.y >= 0.0);
    let radius = min(corner * w, min(half_size.x, half_size.y));
    let q = abs(p) - half_size + radius;
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

fn clip_coverage(input: QuadVertex, item: QuadInstance) -> f32 {
    let position = input.surface_position;
    // Sample derivatives uniformly. The storage-driven clip chain can diverge across quads.
    let dx = dpdx(position);
    let dy = dpdy(position);
    if outside_clip(input, item.clip_rect) { return 0.0; }
    var coverage = 1.0;
    var index = item.auxiliary.x;
    while index != 0u {
        let shape = instances[index];
        let local = clip_local(shape, position);
        if local.z <= 0.0 { return 0.0; }
        let distance = clip_distance(shape, local);
        let gradient = vec2<f32>(clip_distance(shape, local + clip_local(shape, dx)),
                                 clip_distance(shape, local + clip_local(shape, dy))) - distance;
        let aa = max(length(gradient), 0.00001);
        coverage = min(coverage, clamp(0.5 - distance / aa, 0.0, 1.0));
        if coverage == 0.0 { return 0.0; }
        index = shape.auxiliary.x;
    }
    return coverage;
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
