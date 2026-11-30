//! Shared private ABI for the shaders that read the packed primitive stream.

pub(super) const PRIMITIVE_SHADER_PRELUDE: &str = r"
@group(0) @binding(1) var<storage, read> fret_instances: array<vec4<u32>>;

fn fret_float_word(word: u32) -> vec4<f32> {
    return bitcast<vec4<f32>>(fret_instances[word]);
}

fn fret_primitive_vertex(vertex: u32, first_word: u32) -> FretVertex {
    return fret_vertex_from_bounds(vertex, first_word, fret_float_word(first_word), vec2<f32>(0.0));
}

fn fret_aux_record(handle: u32) -> u32 {
    return fret_globals.primitive_aux_start + handle - 1u;
}

fn fret_sampled_color(texel: vec4<f32>, tint: vec4<f32>, flags: u32) -> vec4<f32> {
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
    return fret_target_color(vec4<f32>(rgb * tint.rgb * weight, texel.a * tint.a));
}
";
