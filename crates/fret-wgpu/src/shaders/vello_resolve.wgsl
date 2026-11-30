@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var<uniform> scene_extent: vec2<u32>;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
}

fn scene_texel(position: vec2<f32>) -> vec4<f32> {
    // Extend edge texels into the backing padding so mips preserve image boundaries.
    let texel = min(vec2<u32>(position), scene_extent - vec2<u32>(1u));
    return textureLoad(source, texel, 0);
}

@fragment
fn fs_pad(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return scene_texel(position.xy);
}

@fragment
fn fs_color(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let color = scene_texel(position.xy);
    if color.a <= 0.0 { return vec4<f32>(0.0); }
    let srgb = max(color.rgb / color.a, vec3<f32>(0.0));
    let linear = select(srgb / 12.92, pow((srgb + 0.055) / 1.055, vec3<f32>(2.4)),
                        srgb > vec3<f32>(0.04045));
    return vec4<f32>(linear * color.a, color.a);
}

@fragment
fn fs_mip(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let size = textureDimensions(source);
    let destination = max(size / vec2<u32>(2u), vec2<u32>(1u));
    let start = vec2<u32>(position.xy) * size / destination;
    let end = (vec2<u32>(position.xy) + vec2<u32>(1u)) * size / destination;
    var color = vec4<f32>(0.0);
    for (var y = start.y; y < end.y; y += 1u) {
        for (var x = start.x; x < end.x; x += 1u) {
            color += textureLoad(source, vec2<u32>(x, y), 0);
        }
    }
    let count = end - start;
    return color / f32(count.x * count.y);
}
