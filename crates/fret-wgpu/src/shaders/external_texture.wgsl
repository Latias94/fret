@group(2) @binding(0) var image: texture_2d<f32>;
@group(2) @binding(1) var image_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> QuadVertex {
    return quad_vertex(vertex, instance, 0.0);
}

@fragment
fn fs_main(input: QuadVertex) -> @location(0) vec4<f32> {
    let item = instances[input.instance];
    let uv = item.params[1];
    let texel = textureSample(image, image_sampler, mix(uv.xy, uv.zw, input.unit));
    if outside_clip(input, item.clip_rect) { discard; }
    let tint = item.params[0];
    if globals.premultiplied_alpha != 0u {
        return vec4<f32>(texel.rgb * tint.rgb * tint.a, texel.a * tint.a);
    }
    return premultiply(texel * tint);
}
