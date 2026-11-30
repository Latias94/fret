@group(2) @binding(0) var atlas: texture_2d<f32>;
@group(2) @binding(1) var atlas_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> QuadVertex {
    return quad_vertex(vertex, instance, 0.0);
}

fn glyph_coverage(mask: f32, color: vec3<f32>) -> f32 {
    // Preserve blank pixels and solid stems. Extra contrast favors darker ink.
    if mask == 0.0 || mask == 1.0 { return mask; }
    let luminance = clamp(dot(color, vec3<f32>(0.2126, 0.7152, 0.0722)), 0.0, 1.0);
    let contrast = globals.contrast * (1.0 - luminance);
    var coverage = clamp(mask + contrast * mask * (1.0 - mask), 0.0, 1.0);
    if coverage == 0.0 || coverage == 1.0 { return coverage; }
    if globals.gamma != 1.0 {
        coverage = pow(coverage, 1.0 / max(globals.gamma, 0.00001));
    }
    if globals.target_encoding == 1u {
        // Hardware sRGB blends in linear light. Convert the display-space edge
        // weight using dark-on-white and light-on-black as the luminance endpoints.
        let linear = srgb_to_linear(vec3<f32>(coverage, 1.0 - coverage, 0.0));
        coverage = mix(1.0 - linear.y, linear.x, luminance);
    }
    return coverage;
}

@fragment
fn fs_main(input: QuadVertex) -> @location(0) vec4<f32> {
    let item = instances[input.instance];
    let uv = item.params[1];
    let texel = textureSample(atlas, atlas_sampler, mix(uv.xy, uv.zw, input.unit));
    let clip = clip_coverage(input, item);
    if clip == 0.0 { discard; }
    let color = item.params[0];
    if item.params[2].x != 0.0 {
        return target_color(texel * (color.a * clip));
    }
    let coverage = glyph_coverage(texel.r, color.rgb);
    if coverage == 0.0 { return vec4<f32>(0.0); }
    let alpha = color.a * coverage * clip;
    return target_color(vec4<f32>(color.rgb * alpha, alpha));
}
