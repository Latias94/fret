@group(1) @binding(0) var atlas: texture_2d<f32>;
@group(1) @binding(1) var atlas_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> FretVertex {
    return fret_primitive_vertex(vertex, instance * 4u);
}

fn slice_axis(t: f32, dst_size: f32, src_size: f32, borders: vec2<f32>, inset_scale: f32) -> f32 {
    let largest = max(borders.x, borders.y);
    if largest == 0.0 { return t * src_size; }
    // Normalize before adding so even oversized finite borders retain their weights.
    let weights = borders / largest;
    let total = weights.x + weights.y;
    let dst = weights * min(largest / inset_scale, dst_size / total);
    let src = weights * min(largest, src_size / total);
    let x = t * dst_size;
    if x < dst.x && dst.x > 0.0 { return x / dst.x * src.x; }
    if x > dst_size - dst.y {
        return src_size - (dst_size - x) / max(dst.y, 0.00001) * src.y;
    }
    let center = max(dst_size - dst.x - dst.y, 0.00001);
    return src.x + (x - dst.x) / center * (src_size - src.x - src.y);
}

fn atlas_coord(coord: f32, lo: f32, hi: f32, atlas_size: f32) -> f32 {
    // Full texture axes and UV ranges extending beyond the texture use sampler addressing.
    if lo >= 0.0 && hi <= 1.0 && hi - lo < 1.0 {
        let inset = min(0.5 / atlas_size, 0.5 * (hi - lo));
        return clamp(coord, lo + inset, hi - inset);
    }
    return coord;
}

@fragment
fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
    let word = input.instance;
    let refs = fret_instances[word + 3u];
    let uv = fret_float_word(word + 2u);
    let atlas_size = vec2<f32>(textureDimensions(atlas));
    let image_size = abs(uv.zw - uv.xy) * atlas_size;
    let fit = (refs.y >> 3u) & 3u;
    var size = fret_float_word(word).zw;
    var t = input.unit;
    var outside = false;
    if fit != 0u && all(image_size > vec2<f32>(0.0)) {
        // Use the live view extent so a texture swap can reuse prepared instance data.
        let ratio = size / image_size;
        let scale = select(max(ratio.x, ratio.y), min(ratio.x, ratio.y), fit == 1u);
        let fitted = image_size * scale;
        outside = !all(fitted > vec2<f32>(0.0));
        if !outside {
            t = 0.5 + (t - 0.5) * size / fitted;
            size = fitted;
            if fit == 1u {
                outside = any(t < vec2<f32>(0.0)) || any(t >= vec2<f32>(1.0));
                // Letterbox fragments still supply neighbors for the texture gradients.
                t = clamp(t, vec2<f32>(0.0), vec2<f32>(1.0));
            }
        }
    }
    if refs.z != 0u {
        let insets = fret_float_word(fret_aux_record(refs.z));
        let inset_scale = bitcast<f32>(refs.w);
        t = vec2<f32>(slice_axis(t.x, size.x, image_size.x, insets.xy, inset_scale),
                      slice_axis(t.y, size.y, image_size.y, insets.zw, inset_scale)) / max(image_size, vec2<f32>(0.00001));
    }
    let lo = min(uv.xy, uv.zw);
    let hi = max(uv.xy, uv.zw);
    let raw_coord = mix(uv.xy, uv.zw, t);
    let coord = vec2<f32>(atlas_coord(raw_coord.x, lo.x, hi.x, atlas_size.x),
                          atlas_coord(raw_coord.y, lo.y, hi.y, atlas_size.y));
    let texel = textureSampleGrad(atlas, atlas_sampler, coord, dpdx(raw_coord), dpdy(raw_coord));
    let coverage = fret_clip_coverage(input, refs.x);
    if coverage == 0.0 || outside { discard; }
    return fret_sampled_color(texel, fret_float_word(word + 1u), refs.y) * coverage;
}
