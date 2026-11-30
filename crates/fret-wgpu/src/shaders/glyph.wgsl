// GlyphMaskKind encoded in QuadInstance.params[2].x.
const MONOCHROME_TEXT: u32 = 0u;
const COLOR_BITMAP: u32 = 1u;
const LINEAR_ICON: u32 = 2u;

@group(2) @binding(0) var atlas: texture_2d<f32>;
@group(2) @binding(1) var atlas_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> QuadVertex {
    return quad_vertex(vertex, instance, 0.0);
}

fn linear_to_srgb(linear: f32) -> f32 {
    if linear <= 0.0031308 { return 12.92 * linear; }
    return 1.055 * pow(linear, 1.0 / 2.4) - 0.055;
}

fn glyph_coverage(mask: f32, color: vec3<f32>) -> f32 {
    // Preserve blank pixels and solid stems. Extra contrast favors darker ink.
    if mask == 0.0 || mask == 1.0 { return mask; }
    let luminance = clamp(dot(color, vec3<f32>(0.2126, 0.7152, 0.0722)), 0.0, 1.0);
    let lightness = linear_to_srgb(luminance);
    let contrast = globals.contrast * (1.0 - lightness);
    var coverage = clamp(mask + contrast * mask * (1.0 - mask), 0.0, 1.0);
    if coverage == 0.0 || coverage == 1.0 { return coverage; }
    if globals.gamma != 1.0 {
        coverage = pow(coverage, 1.0 / max(globals.gamma, 0.00001));
    }
    if globals.glyph_display_srgb != 0u {
        // Hardware sRGB and its isolated layers blend in linear light. Interpolate
        // the display-space edge weight between dark-on-white and light-on-black.
        let linear = srgb_to_linear(vec3<f32>(coverage, 1.0 - coverage, 0.0));
        coverage = mix(1.0 - linear.y, linear.x, lightness);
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
    var coverage: f32;
    switch u32(item.params[2].x) {
        case MONOCHROME_TEXT: { coverage = glyph_coverage(texel.r, color.rgb); }
        case COLOR_BITMAP: { return target_color(texel * (color.a * clip)); }
        case LINEAR_ICON: { coverage = texel.r; }
        default: { return vec4<f32>(0.0); }
    }
    if coverage == 0.0 { return vec4<f32>(0.0); }
    let alpha = color.a * coverage * clip;
    return target_color(vec4<f32>(color.rgb * alpha, alpha));
}
