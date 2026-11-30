// Keep the frame layout shared by the public ABI and the backend's private primitive shaders.
macro_rules! frame_prelude {
    ($trailing_globals:literal) => { concat!(
        r"
struct FretGlobals {
    view_proj: mat4x4<f32>,
    local_transform: mat4x4<f32>,
    viewport_size: vec2<f32>,
    attachment_size: vec2<f32>,
    scale_factor: f32,
    hdr_white_scale: f32,
    flags: u32,
",
        $trailing_globals,
        r"
}
const FRET_SOFTWARE_SRGB: u32 = 1u;

struct FretClip {
    rect: vec4<f32>,
    bounds: vec4<f32>,
    inverse_x: vec4<f32>,
    inverse_y: vec4<f32>,
    inverse_w: vec4<f32>,
    radii: vec4<f32>,
    refs: vec4<u32>,
}
struct FretVertex {
    @builtin(position) position: vec4<f32>,
    @location(0) point: vec2<f32>,
    @location(1) unit: vec2<f32>,
    @location(2) surface_position: vec4<f32>,
    @location(3) @interpolate(flat) instance: u32,
}
@group(0) @binding(0) var<uniform> fret_globals: FretGlobals;
@group(0) @binding(2) var<storage, read> fret_clips: array<FretClip>;

fn fret_vertex(point: vec2<f32>, unit: vec2<f32>, instance: u32) -> FretVertex {
    let surface = fret_globals.local_transform * vec4<f32>(point, 0.0, 1.0);
    return FretVertex(fret_globals.view_proj * surface, point, unit, surface, instance);
}

fn fret_vertex_from_bounds(vertex: u32, instance: u32, bounds: vec4<f32>, pad: vec2<f32>) -> FretVertex {
    let unit = vec2<f32>(f32(vertex >> 1u), f32(vertex & 1u));
    let point = bounds.xy - pad + unit * (bounds.zw + 2.0 * pad);
    return fret_vertex(point, unit, instance);
}

fn fret_viewport_clip() -> vec4<f32> {
    return vec4<f32>(vec2<f32>(0.0), fret_globals.viewport_size / fret_globals.scale_factor);
}

fn fret_outside_clip(input: FretVertex, rect: vec4<f32>) -> bool {
    let surface = input.surface_position;
    if surface.w <= 0.0 { return true; }
    let point = surface.xy / surface.w;
    return any(point < rect.xy) || any(point >= rect.zw);
}

fn fret_clip_local(clip: FretClip, position: vec4<f32>) -> vec3<f32> {
    return vec3<f32>(dot(clip.inverse_x, position), dot(clip.inverse_y, position),
                     dot(clip.inverse_w, position));
}

fn fret_clip_distance(clip: FretClip, local: vec3<f32>) -> f32 {
    // Scaling the SDF by w preserves its zero contour without dividing at the horizon.
    let w = max(local.z, 0.0);
    let half_size = (clip.bounds.zw * 0.5) * w;
    let p = local.xy - clip.bounds.xy * w - half_size;
    let r = clip.radii;
    let corner = select(select(r.x, r.y, p.x >= 0.0), select(r.w, r.z, p.x >= 0.0), p.y >= 0.0);
    let radius = min(corner * w, min(half_size.x, half_size.y));
    let q = abs(p) - half_size + radius;
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

fn fret_clip_coverage(input: FretVertex, handle: u32) -> f32 {
    let position = input.surface_position;
    // Sample derivatives uniformly before traversing the storage-driven chain.
    let dx = dpdx(position);
    let dy = dpdy(position);
    var rect = fret_viewport_clip();
    if handle != 0u { rect = fret_clips[handle - 1u].rect; }
    if fret_outside_clip(input, rect) { return 0.0; }
    var coverage = 1.0;
    var index = handle;
    while index != 0u {
        let clip = fret_clips[index - 1u];
        if clip.refs.y != 0u {
            let local = fret_clip_local(clip, position);
            if local.z <= 0.0 { return 0.0; }
            let distance = fret_clip_distance(clip, local);
            let gradient = vec2<f32>(fret_clip_distance(clip, local + fret_clip_local(clip, dx)),
                                     fret_clip_distance(clip, local + fret_clip_local(clip, dy))) - distance;
            let aa = max(length(gradient), 0.00001);
            coverage = min(coverage, clamp(0.5 - distance / aa, 0.0, 1.0));
            if coverage == 0.0 { return 0.0; }
        }
        index = clip.refs.x;
    }
    return coverage;
}

fn fret_premultiply(color: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(color.rgb * color.a, color.a);
}

fn fret_target_color(color: vec4<f32>) -> vec4<f32> {
    let rgb = color.rgb * fret_globals.hdr_white_scale;
    if (fret_globals.flags & FRET_SOFTWARE_SRGB) != 0u {
        if color.a <= 0.0 { return vec4<f32>(0.0); }
        let straight = clamp(rgb / color.a, vec3<f32>(0.0), vec3<f32>(1.0));
        let cutoff = vec3<f32>(0.0031308);
        let srgb = select(1.055 * pow(max(straight, cutoff), vec3<f32>(1.0 / 2.4)) - 0.055,
                          12.92 * straight, straight <= cutoff);
        return vec4<f32>(srgb * color.a, color.a);
    }
    return vec4<f32>(rgb, color.a);
}

fn fret_srgb_to_linear(rgb: vec3<f32>) -> vec3<f32> {
    let base = max((rgb + 0.055) / 1.055, vec3<f32>(0.04045 / 12.92));
    return select(pow(base, vec3<f32>(2.4)), rgb / 12.92, rgb <= vec3<f32>(0.04045));
}

"
    )
    };
}

/// Shared frame layout used to compile Fret's private primitive shaders.
#[doc(hidden)]
pub const FRAME_SHADER_PRELUDE: &str = frame_prelude!(
    r"
    primitive_aux_start: u32,
    glyph_tuning: vec2<f32>,
    reserved: vec2<u32>,
"
);

/// WGSL ABI for custom materials. Prefix this to the shader or import its definitions with WESL.
/// Fret owns group 0. The material may use groups 1 through 3. The trailing members of
/// `FretGlobals` are reserved. `fret_quad_vertex` emits a counterclockwise triangle strip
/// for screen overlays and for world-space panels viewed from their local positive Z side.
/// Call `fret_clip_coverage(input, item.clip)` before divergent fragment control flow and multiply
/// the premultiplied output by the coverage. `fret_target_color` applies HDR white and transfer.
pub const QUAD_SHADER_PRELUDE: &str = concat!(
    frame_prelude!(
        r"
    reserved0: u32,
    reserved1: vec4<u32>,
"
    ),
    r"
struct FretMaterialInstance {
    bounds: vec4<f32>,
    payload: array<vec4<u32>, 4>,
    clip: u32,
    payload_len: u32,
    opacity: f32,
    reserved: u32,
}
@group(0) @binding(1) var<storage, read> fret_instances: array<FretMaterialInstance>;

fn fret_quad_vertex(vertex: u32, instance: u32, padding: f32) -> FretVertex {
    return fret_vertex_from_bounds(vertex, instance, fret_instances[instance].bounds, vec2<f32>(padding));
}

fn fret_material_opacity(item: FretMaterialInstance) -> f32 { return item.opacity; }
fn fret_material_payload_len(item: FretMaterialInstance) -> u32 { return item.payload_len; }
fn fret_material_payload_vec4(item: FretMaterialInstance, i: u32) -> vec4<f32> {
    return bitcast<vec4<f32>>(item.payload[min(i, 3u)]);
}
"
);
