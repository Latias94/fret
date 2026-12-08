const FRET_GLYPH_DISPLAY_SRGB: u32 = 2u;
const FRET_TUNE_GLYPH_COVERAGE: u32 = 8u;
const FRET_EXACT_GLYPH_GRID: u32 = 16u;

@group(1) @binding(0) var atlas: texture_2d<f32>;
@group(1) @binding(0) var distance_atlas: texture_2d_array<f32>;
@group(1) @binding(1) var atlas_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> FretVertex {
    return fret_primitive_vertex(vertex, instance * 3u);
}

fn glyph_encode_srgb(linear: f32) -> f32 {
    if linear <= 0.0031308 { return 12.92 * linear; }
    return 1.055 * pow(linear, 1.0 / 2.4) - 0.055;
}

fn glyph_decode_srgb(value: f32) -> f32 {
    return fret_srgb_to_linear(vec3<f32>(value)).x;
}

fn clamp_unit(value: f32) -> f32 {
    return saturate(value);
}

fn glyph_coverage(mask: f32, color: vec3<f32>, packed_mask: u32) -> f32 {
    // Preserve blank pixels and solid stems.
    if mask == 0.0 || mask == 1.0 { return mask; }
    var coverage = mask;
    let strength = glyph_strength(packed_mask);
    if strength > 0.0 && (fret_globals.flags & FRET_TUNE_GLYPH_COVERAGE) != 0u {
        let brightness = glyph_brightness(color.r, color.g, color.b);
        let ratios = fret_globals.gamma_ratios;
        coverage = glyph_calibrate(mask, glyph_contrast(brightness, fret_globals.glyph_contrast),
                                   ratios.x * brightness + ratios.y, ratios.z * brightness + ratios.w,
                                   strength);
    }
    if (fret_globals.flags & FRET_GLYPH_DISPLAY_SRGB) != 0u {
        coverage = glyph_display_coverage(coverage, glyph_display_lightness(color.r, color.g, color.b));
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
    } else if (refs.w & EXACT_TEXEL) != 0u && (fret_globals.flags & FRET_EXACT_GLYPH_GRID) != 0u {
        let coord = clamp(vec2<i32>(pos), vec2<i32>(texel_min), vec2<i32>(texel_max) - vec2<i32>(1));
        texel = textureLoad(atlas, coord, 0);
    } else {
        texel = textureSampleLevel(atlas, atlas_sampler, pos / vec2<f32>(textureDimensions(atlas)), 0.0);
    }
    let clip = fret_clip_coverage(input, refs.x);
    if clip == 0.0 { discard; }
    let color = fret_float_word(word + 1u);
    var coverage: f32;
    switch refs.w & GLYPH_KIND_MASK {
        case MONOCHROME_TEXT: { coverage = glyph_coverage(texel.r, color.rgb, refs.w); }
        case COLOR_BITMAP: { return fret_target_color(texel * (color.a * clip)); }
        case LINEAR_ICON: { coverage = texel.r; }
        case COLOR_TINT_MASK: { coverage = texel.a; }
        default: { return vec4<f32>(0.0); }
    }
    if coverage == 0.0 { return vec4<f32>(0.0); }
    let alpha = color.a * coverage * clip;
    return fret_target_color(vec4<f32>(color.rgb * alpha, alpha));
}

@fragment
fn fs_distance(input: FretVertex) -> @location(0) vec4<f32> {
    let word = input.instance;
    let refs = fret_instances[word + 2u];
    let low = vec2<f32>(vec2<u32>(refs.y & 0xffffu, refs.y >> 16u));
    let high = vec2<f32>(vec2<u32>(refs.z & 0xffffu, refs.z >> 16u));
    let pos = clamp(mix(low, high, input.unit), low + 0.5, high - 0.5);
    let uv = pos / vec2<f32>(textureDimensions(distance_atlas));
    let field = textureSampleLevel(distance_atlas, atlas_sampler, uv, i32(refs.w >> 16u), 0.0).r;
    let aa = max(fwidth(field), 1.0 / 255.0);
    let mask = saturate((field - 128.0 / 255.0) / aa + 0.5);
    let clip = fret_clip_coverage(input, refs.x);
    if clip == 0.0 || mask == 0.0 { discard; }
    let color = fret_float_word(word + 1u);
    let alpha = color.a * glyph_coverage(mask, color.rgb, refs.w) * clip;
    return fret_target_color(vec4<f32>(color.rgb * alpha, alpha));
}
