@group(2) @binding(0) var atlas: texture_2d<f32>;
@group(2) @binding(1) var atlas_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> QuadVertex {
    return quad_vertex(vertex, instance, 0.0);
}

@fragment
fn fs_main(input: QuadVertex) -> @location(0) vec4<f32> {
    let item = instances[input.instance];
    let uv = item.params[1];
    let texel = textureSample(atlas, atlas_sampler, mix(uv.xy, uv.zw, input.unit));
    if outside_clip(input, item.clip_rect) { discard; }
    let color = item.params[0];
    if item.params[2].x != 0.0 {
        return target_color(texel * color.a);
    }
    let coverage = clamp(texel.r + globals.contrast * texel.r * (1.0 - texel.r), 0.0, 1.0);
    if coverage == 0.0 { return vec4<f32>(0.0); }
    let alpha = color.a * pow(coverage, 1.0 / max(globals.gamma, 0.00001));
    return target_color(vec4<f32>(color.rgb * alpha, alpha));
}
