// Glyph mask kind encoded in the final word of each glyph instance.
const MONOCHROME_TEXT: u32 = 0u;
const COLOR_BITMAP: u32 = 1u;
const LINEAR_ICON: u32 = 2u;
const COLOR_TINT_MASK: u32 = 3u;
const FRET_GLYPH_DISPLAY_SRGB: u32 = 2u;
const FRET_TUNE_GLYPH_COVERAGE: u32 = 8u;

@group(1) @binding(0) var atlas: texture_2d<f32>;
@group(1) @binding(1) var atlas_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> FretVertex {
    return fret_primitive_vertex(vertex, instance * 3u);
}

fn linear_to_srgb(linear: f32) -> f32 {
    if linear <= 0.0031308 { return 12.92 * linear; }
    return 1.055 * pow(linear, 1.0 / 2.4) - 0.055;
}

fn calibrated_coverage(mask: f32, color: vec3<f32>) -> f32 {
    let rgb = clamp(color, vec3<f32>(0.0), vec3<f32>(1.0));
    let srgb = vec3<f32>(linear_to_srgb(rgb.r), linear_to_srgb(rgb.g), linear_to_srgb(rgb.b));
    let brightness = dot(srgb, vec3<f32>(0.30, 0.59, 0.11));
    let contrast = fret_globals.glyph_contrast * saturate(4.0 * (0.75 - brightness));
    let alpha = mask * (contrast + 1.0) / (mask * contrast + 1.0);
    let ratios = fret_globals.gamma_ratios;
    let correction = (ratios.x * brightness + ratios.y) * alpha + (ratios.z * brightness + ratios.w);
    return clamp(alpha + alpha * (1.0 - alpha) * correction, 0.0, 1.0);
}

fn glyph_coverage(mask: f32, color: vec3<f32>) -> f32 {
    // Preserve blank pixels and solid stems.
    if mask == 0.0 || mask == 1.0 { return mask; }
    var coverage = mask;
    if (fret_globals.flags & FRET_TUNE_GLYPH_COVERAGE) != 0u {
        coverage = calibrated_coverage(mask, color);
    }
    if (fret_globals.flags & FRET_GLYPH_DISPLAY_SRGB) != 0u {
        // Interpolate the display-space edge weight between dark-on-white and light-on-black.
        let luminance = clamp(dot(color, vec3<f32>(0.2126, 0.7152, 0.0722)), 0.0, 1.0);
        let lightness = linear_to_srgb(luminance);
        let linear = fret_srgb_to_linear(vec3<f32>(coverage, 1.0 - coverage, 0.0));
        coverage = mix(1.0 - linear.y, linear.x, lightness);
    }
    return coverage;
}

@fragment
fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
    let word = input.instance;
    let refs = fret_instances[word + 2u];
    let texel_min = vec2<f32>(vec2<u32>(refs.y & 0xffffu, refs.y >> 16u));
    let texel_max = vec2<f32>(vec2<u32>(refs.z & 0xffffu, refs.z >> 16u));
    let pos = mix(texel_min, texel_max, input.unit);
    var texel: vec4<f32>;
    if (fret_globals.flags & FRET_WORLD_RASTER_FILTER) != 0u {
        texel = fret_sample_raster_tile(atlas, atlas_sampler, pos, texel_min, texel_max, dpdx(pos), dpdy(pos));
    } else {
        texel = textureSampleLevel(atlas, atlas_sampler, pos / vec2<f32>(textureDimensions(atlas)), 0.0);
    }
    let clip = fret_clip_coverage(input, refs.x);
    if clip == 0.0 { discard; }
    let color = fret_float_word(word + 1u);
    var coverage: f32;
    switch refs.w {
        case MONOCHROME_TEXT: { coverage = glyph_coverage(texel.r, color.rgb); }
        case COLOR_BITMAP: { return fret_target_color(texel * (color.a * clip)); }
        case LINEAR_ICON: { coverage = texel.r; }
        case COLOR_TINT_MASK: { coverage = texel.a; }
        default: { return vec4<f32>(0.0); }
    }
    if coverage == 0.0 { return vec4<f32>(0.0); }
    let alpha = color.a * coverage * clip;
    return fret_target_color(vec4<f32>(color.rgb * alpha, alpha));
}
