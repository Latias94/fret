//! Shared private ABI for the shaders that read the packed primitive stream.

pub(super) const PRIMITIVE_SHADER_PRELUDE: &str = r"
@group(0) @binding(1) var<storage, read> fret_instances: array<vec4<u32>>;
const FRET_WORLD_RASTER_FILTER: u32 = 4u;

fn fret_float_word(word: u32) -> vec4<f32> {
    return bitcast<vec4<f32>>(fret_instances[word]);
}

fn fret_primitive_vertex(vertex: u32, first_word: u32) -> FretVertex {
    return fret_vertex_from_bounds(vertex, first_word, fret_float_word(first_word), vec2<f32>(0.0));
}

fn fret_aux_record(handle: u32) -> u32 {
    return fret_globals.primitive_aux_start + handle - 1u;
}

fn fret_sampled_linear(texel: vec4<f32>, tint: vec4<f32>, flags: u32) -> vec4<f32> {
    let associated = (flags & 1u) != 0u;
    var rgb = texel.rgb;
    if (flags & 2u) != 0u {
        if associated {
            if texel.a > 0.0 {
                rgb = fret_srgb_to_linear(min(rgb / texel.a, vec3<f32>(1.0))) * texel.a;
            } else {
                rgb = vec3<f32>(0.0);
            }
        } else {
            rgb = fret_srgb_to_linear(rgb);
        }
    }
    let weight = tint.a * select(texel.a, 1.0, associated);
    return vec4<f32>(rgb * tint.rgb * weight, texel.a * tint.a);
}

fn fret_sampled_color(texel: vec4<f32>, tint: vec4<f32>, flags: u32) -> vec4<f32> {
    return fret_target_color(fret_sampled_linear(texel, tint, flags));
}

fn fret_load_nearest_region(tex: texture_2d<f32>, coord: vec2<f32>, rect: vec4<f32>) -> vec4<f32> {
    let size = vec2<f32>(textureDimensions(tex));
    let last = vec2<i32>(size) - 1;
    let lo = vec2<i32>(floor(min(rect.xy, rect.zw) * size));
    let hi = max(vec2<i32>(ceil(max(rect.xy, rect.zw) * size)) - 1, lo);
    let pixel = clamp(vec2<i32>(floor(coord * size)), clamp(lo, vec2<i32>(0), last),
                     clamp(hi, vec2<i32>(0), last));
    return textureLoad(tex, pixel, 0);
}

fn fret_sample_raster_tile(tex: texture_2d<f32>, samp: sampler, texel: vec2<f32>,
                           texel_min: vec2<f32>, texel_max: vec2<f32>,
                           dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    let size = vec2<f32>(textureDimensions(tex));
    let lo = texel_min + 0.5;
    let hi = texel_max - 0.5;
    // Bilinear filtering covers unit footprints. Supersample steeper projections.
    if max(dot(dx, dx), dot(dy, dy)) > 1.25 * 1.25 {
        let a = (3.0 * dx + dy) * 0.125;
        let b = (3.0 * dy - dx) * 0.125;
        return 0.25 * (textureSampleLevel(tex, samp, clamp(texel + a, lo, hi) / size, 0.0)
            + textureSampleLevel(tex, samp, clamp(texel - a, lo, hi) / size, 0.0)
            + textureSampleLevel(tex, samp, clamp(texel + b, lo, hi) / size, 0.0)
            + textureSampleLevel(tex, samp, clamp(texel - b, lo, hi) / size, 0.0));
    }
    return textureSampleLevel(tex, samp, texel / size, 0.0);
}
";
