@group(1) @binding(0) var atlas: texture_2d<f32>;
@group(1) @binding(1) var atlas_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> FretVertex {
    return fret_primitive_vertex(vertex, instance * 4u);
}

const SLICE_EPSILON: f32 = 0.00001;
const TAU: f32 = 6.283185307179586;

struct SliceSample {
    unit: f32,
    center: bool,
    slope: f32,
}

fn slice_axis(t: f32, dst_size: f32, src_size: f32, borders: vec2<f32>, inset_scale: f32, mode: u32) -> SliceSample {
    let largest = max(borders.x, borders.y);
    if largest == 0.0 && mode == 0u { return SliceSample(t, true, 1.0); }
    var dst = vec2<f32>(0.0);
    var src = vec2<f32>(0.0);
    if largest > 0.0 {
        // Normalize before adding so even oversized finite borders retain their weights.
        let weights = borders / largest;
        let total = weights.x + weights.y;
        dst = weights * min(largest / inset_scale, dst_size / total);
        src = weights * min(largest, src_size / total);
    }
    let x = t * dst_size;
    let extent = max(src_size, SLICE_EPSILON);
    if x < dst.x && dst.x > 0.0 {
        return SliceSample(x / dst.x * src.x / extent, false, (dst_size / dst.x) * (src.x / extent));
    }
    if x > dst_size - dst.y && dst.y > 0.0 {
        let texel = src_size - (dst_size - x) / dst.y * src.y;
        return SliceSample(texel / extent, false, (dst_size / dst.y) * (src.y / extent));
    }
    let dst_center = max(dst_size - dst.x - dst.y, SLICE_EPSILON);
    let src_center = src_size - src.x - src.y;
    if mode == 0u || src_center <= SLICE_EPSILON {
        let texel = src.x + (x - dst.x) / dst_center * src_center;
        return SliceSample(texel / extent, true, (dst_size / dst_center) * (max(src_center, 0.0) / extent));
    }
    let natural = max(src_center / inset_scale, SLICE_EPSILON);
    var phase = (x - dst.x) / natural;
    var rate = 1.0 / natural;
    if mode == 2u {
        let repeats = max(floor(dst_center / natural + 0.5), 1.0);
        phase = (x - dst.x) / dst_center * repeats;
        rate = repeats / dst_center;
    }
    let inset = min(0.5, src_center * 0.5);
    let texel = clamp((phase - floor(phase)) * src_center, inset, src_center - inset);
    return SliceSample((src.x + texel) / extent, true, rate * (src_center / extent) * dst_size);
}

fn radial_contains(t: vec2<f32>, amount: f32, start_angle: f32, direction: f32) -> bool {
    if amount <= 0.0 { return false; }
    if amount >= 1.0 || all(t == vec2<f32>(0.5)) { return true; }
    let angle = atan2(t.x - 0.5, 0.5 - t.y);
    let turns = direction * (angle - start_angle) / TAU;
    return turns - floor(turns) <= amount;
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
    var inset_scale = bitcast<f32>(refs.w);
    if (refs.y & (1u << 10u)) != 0u {
        let fill = fret_float_word(fret_aux_record(refs.w));
        inset_scale = fill.x;
        outside = outside || !radial_contains(t, fill.y, fill.z, fill.w);
    }
    let fitted_dx = dpdx(t);
    let fitted_dy = dpdy(t);
    var grad_scale = uv.zw - uv.xy;
    if refs.z != 0u {
        let insets = fret_float_word(fret_aux_record(refs.z));
        let horizontal = slice_axis(t.x, size.x, image_size.x, insets.xy, inset_scale, (refs.y >> 5u) & 3u);
        let vertical = slice_axis(t.y, size.y, image_size.y, insets.zw, inset_scale, (refs.y >> 7u) & 3u);
        outside = outside || ((refs.y & (1u << 9u)) != 0u && horizontal.center && vertical.center);
        t = vec2<f32>(horizontal.unit, vertical.unit);
        grad_scale *= vec2<f32>(horizontal.slope, vertical.slope);
    }
    let lo = min(uv.xy, uv.zw);
    let hi = max(uv.xy, uv.zw);
    let raw_coord = mix(uv.xy, uv.zw, t);
    let coord = vec2<f32>(atlas_coord(raw_coord.x, lo.x, hi.x, atlas_size.x),
                          atlas_coord(raw_coord.y, lo.y, hi.y, atlas_size.y));
    let dx = fitted_dx * grad_scale;
    let dy = fitted_dy * grad_scale;
    let texel = textureSampleGrad(atlas, atlas_sampler, coord, dx, dy);
    let coverage = fret_clip_coverage(input, refs.x);
    if coverage == 0.0 || outside { discard; }
    return fret_sampled_color(texel, fret_float_word(word + 1u), refs.y) * coverage;
}
