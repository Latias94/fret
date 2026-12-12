@group(1) @binding(0) var atlas: texture_2d<f32>;
@group(1) @binding(1) var atlas_sampler: sampler;

struct BgImagePayload {
    asset_id: u32,
    modes: u32,
    reserved: vec2<u32>,
    tint: vec4<f32>,
    insets: vec4<f32>,
}

@group(2) @binding(0) var<storage, read> bg_images: array<BgImagePayload>;
@group(2) @binding(1) var bg_image_linear: sampler;
@group(2) @binding(2) var bg_image_nearest: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> FretVertex {
    return fret_primitive_vertex(vertex, instance * 4u);
}

const SLICE_EPSILON: f32 = 0.00001;
const FIT_EDGE_EPSILON: f32 = 0.000001;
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

struct FittedImage {
    unit: vec2<f32>,
    size: vec2<f32>,
    outside: bool,
}

fn fit_image(unit: vec2<f32>, dst_size: vec2<f32>, image_size: vec2<f32>, fit: u32, edge_epsilon: f32) -> FittedImage {
    var size = dst_size;
    var t = unit;
    var outside = false;
    if fit >= 1u && fit <= 3u && all(image_size > vec2<f32>(0.0)) {
        // Use the live view extent so a texture swap can reuse prepared instance data.
        let ratio = size / image_size;
        let contain = min(ratio.x, ratio.y);
        var scale = select(contain, max(ratio.x, ratio.y), fit == 2u);
        if fit == 3u { scale = min(contain, 1.0); }
        let fitted = image_size * scale;
        outside = !all(fitted > vec2<f32>(0.0));
        if !outside {
            t = 0.5 + (t - 0.5) * size / fitted;
            size = fitted;
            if fit != 2u {
                // Interpolated units can fall on either side of an exact pixel-center edge.
                let epsilon = min(edge_epsilon * dst_size / fitted, vec2<f32>(0.25));
                outside = any(t < -epsilon) || any(t >= vec2<f32>(1.0) - epsilon);
                // Letterbox fragments still supply neighbors for the texture gradients.
                t = clamp(t, vec2<f32>(0.0), vec2<f32>(1.0));
            }
        }
    }
    return FittedImage(t, size, outside);
}

@fragment
fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
    let word = input.instance;
    let refs = fret_instances[word + 3u];
    let uv = fret_float_word(word + 2u);
    let atlas_size = vec2<f32>(textureDimensions(atlas));
    let image_size = abs(uv.zw - uv.xy) * atlas_size;
    let fitted = fit_image(input.unit, fret_float_word(word).zw, image_size, (refs.y >> 3u) & 3u, 0.0);
    let size = fitted.size;
    var t = fitted.unit;
    var outside = fitted.outside;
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
    let raw_coord = mix(uv.xy, uv.zw, t);
    let coverage = fret_clip_coverage(input, refs.x);
    if coverage == 0.0 || outside { discard; }
    var texel: vec4<f32>;
    if (refs.y & (1u << 11u)) != 0u {
        texel = fret_load_nearest_region(atlas, raw_coord, uv);
    } else {
        let lo = min(uv.xy, uv.zw);
        let hi = max(uv.xy, uv.zw);
        let coord = vec2<f32>(atlas_coord(raw_coord.x, lo.x, hi.x, atlas_size.x),
                              atlas_coord(raw_coord.y, lo.y, hi.y, atlas_size.y));
        texel = textureSampleGrad(atlas, atlas_sampler, coord, fitted_dx * grad_scale, fitted_dy * grad_scale);
    }
    return fret_sampled_color(texel, fret_float_word(word + 1u), refs.y) * coverage;
}

fn straight_bg_texel(texel: vec2<i32>, last: vec2<i32>, flags: u32) -> vec4<f32> {
    let clamped = clamp(texel, vec2<i32>(0), last);
    return fret_sampled_linear(textureLoad(atlas, clamped, 0), vec4<f32>(1.0), flags);
}

fn sample_straight_bg_image(coord: vec2<f32>, size: vec2<f32>, flags: u32) -> vec4<f32> {
    let position = clamp(coord, vec2<f32>(0.0), vec2<f32>(1.0)) * size - 0.5;
    let base = vec2<i32>(floor(position));
    let last = vec2<i32>(size) - 1;
    let weight = fract(position);
    let top = mix(straight_bg_texel(base, last, flags),
                  straight_bg_texel(base + vec2<i32>(1, 0), last, flags), weight.x);
    let bottom = mix(straight_bg_texel(base + vec2<i32>(0, 1), last, flags),
                     straight_bg_texel(base + vec2<i32>(1, 1), last, flags), weight.x);
    return mix(top, bottom, weight.y);
}

@fragment
fn fs_bg_image(input: FretVertex) -> @location(0) vec4<f32> {
    let word = input.instance;
    let refs = fret_instances[word + 3u];
    let payload = bg_images[refs.z];
    let image_size = vec2<f32>(textureDimensions(atlas));
    let fitted = fit_image(input.unit, fret_float_word(word).zw, image_size, payload.modes & 255u, FIT_EDGE_EPSILON);
    let coverage = fret_clip_coverage(input, refs.x);
    if coverage == 0.0 || fitted.outside { discard; }
    let rtl = (refs.y & 4u) != 0u;
    let x_insets = select(payload.insets.zw, payload.insets.wz, rtl);
    let repeat = payload.modes >> 8u;
    let x = slice_axis(fitted.unit.x, fitted.size.x, image_size.x, x_insets, 1.0, repeat & 1u);
    let y = slice_axis(fitted.unit.y, fitted.size.y, image_size.y, payload.insets.xy, 1.0, (repeat >> 1u) & 1u);
    let coord = vec2<f32>(x.unit, y.unit);
    // The payload selects base-level filtering with clamp addressing, as on the CPU.
    var linear: vec4<f32>;
    if ((payload.modes >> 16u) & 255u) == 1u {
        linear = fret_sampled_linear(textureSampleLevel(atlas, bg_image_nearest, coord, 0.0), vec4<f32>(1.0), refs.y);
    } else if (refs.y & 1u) == 0u {
        linear = sample_straight_bg_image(coord, image_size, refs.y);
    } else {
        linear = fret_sampled_linear(textureSampleLevel(atlas, bg_image_linear, coord, 0.0), vec4<f32>(1.0), refs.y);
    }
    return fret_target_color(linear * payload.tint * (bitcast<f32>(refs.w) * coverage));
}
