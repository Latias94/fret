const OUTSET_AA_FLAG: u32 = 2u;
const RING_FLAG: u32 = 4u;
const PROJECTED_AA_FLAG: u32 = 8u;
const DASHED_FLAG: u32 = 1u;
const PADDING_BOX_CLIP_FLAG: u32 = 2u;
const PER_SIDE_BORDER_COLOR_FLAG: u32 = 1u << 14u;

struct GradientPayload {
    header: u32,
    angle: f32,
    center: vec2<f32>,
    colors: array<vec4<f32>, 8>,
    positions: array<f32, 8>,
}

@group(1) @binding(0) var<storage, read> gradients: array<GradientPayload>;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> FretVertex {
    let word = instance * 4u;
    let refs = fret_instances[word + 3u];
    if refs.w != 0u {
        return scroll_vertex(vertex, word, refs);
    }
    let style = fret_float_word(word + 2u);
    let flags = bitcast<u32>(style.y);
    var pad = style.w;
    if (flags & OUTSET_AA_FLAG) != 0u {
        pad += 1.5 / max(fret_globals.scale_factor, 0.00001);
    }
    let bounds = fret_float_word(word);
    let base = fret_vertex_from_bounds(vertex, word, bounds, vec2<f32>(pad));
    if (flags & PROJECTED_AA_FLAG) != 0u {
        return pad_projected_vertex(base, bounds.zw);
    }
    return base;
}

fn scroll_bounds(word: u32, offset: vec4<f32>) -> vec4<f32> {
    let edges = fret_float_word(word);
    let remainder = fret_float_word(fret_aux_record(fret_instances[word + 2u].x));
    let shift = offset.xyxy;
    let sum = edges + shift;
    // Recover the roundoff from adding the high parts before testing the half-pixel edge.
    let added = sum - edges;
    let error = (edges - (sum - added)) + (shift - added);
    let whole = floor(sum);
    let snapped = whole + select(vec4<f32>(0.0), vec4<f32>(1.0),
                                 error + (remainder + offset.zwzw) >= whole + 0.5 - sum);
    return vec4<f32>(snapped.xy, max(vec2<f32>(1.0), snapped.zw - snapped.xy))
        / fret_globals.scale_factor;
}

fn scroll_vertex(vertex: u32, word: u32, refs: vec4<u32>) -> FretVertex {
    let offset = fret_float_word(fret_aux_record(refs.w));
    let bounds = scroll_bounds(word, offset);
    let projected = any(offset != vec4<f32>(0.0));
    let pad = select(vec2<f32>(0.0), projected_max_pad(bounds.zw), projected);
    var clip_rect = fret_viewport_clip();
    if refs.x != 0u {
        clip_rect = fret_clips[refs.x - 1u].rect;
    }
    if any(bounds.xy + bounds.zw + pad <= clip_rect.xy)
        || any(bounds.xy - pad >= clip_rect.zw) {
        let zero = vec2<f32>(0.0);
        let point = vec4<f32>(zero, 0.0, 1.0);
        return FretVertex(point, zero, zero, point, word);
    }
    let base = fret_vertex_from_bounds(vertex, word, bounds, vec2<f32>(0.0));
    if projected {
        return pad_projected_vertex(base, bounds.zw);
    }
    return base;
}

fn projected_max_pad(size: vec2<f32>) -> vec2<f32> {
    return clamp(size * 0.25, vec2<f32>(1.0), vec2<f32>(32.0));
}

fn pad_projected_vertex(base: FretVertex, size: vec2<f32>) -> FretVertex {
    let w = base.position.w;
    if w <= 0.0 || base.surface_position.w <= FRET_MIN_SURFACE_W { return base; }
    let axis_x = fret_globals.view_proj * fret_globals.local_transform[0];
    let axis_y = fret_globals.view_proj * fret_globals.local_transform[1];
    let ndc = base.position.xy / w;
    let pixel_scale = fret_globals.attachment_size * 0.5;
    // These are the screen-space Jacobian columns multiplied by clip w.
    let dx = (axis_x.xy - ndc * axis_x.w) * pixel_scale;
    let dy = (axis_y.xy - ndc * axis_y.w) * pixel_scale;
    let area = abs(dx.x * dy.y - dx.y * dy.x);
    if !(area > 0.0) { return base; }
    // Move to the intersection of the adjacent edges offset by 1.5 attachment pixels.
    let outward = 2.0 * base.unit - 1.0;
    let step = 1.5 * outward * vec2<f32>(length(dy), length(dx)) / area;
    // Invert the perspective divide to recover the local displacement on the same plane.
    let factor = 1.0 - dot(step, vec2<f32>(axis_x.w, axis_y.w));
    if !(factor > 0.0) { return base; }
    // Bound local fringe growth when the UI plane is nearly edge-on.
    let max_pad = projected_max_pad(size);
    let point = base.point + clamp(step * (w / factor), -max_pad, max_pad);
    let surface = fret_globals.local_transform * vec4<f32>(point, 0.0, 1.0);
    let position = fret_globals.view_proj * surface;
    if position.w > 0.0 && surface.w > FRET_MIN_SURFACE_W && all(abs(position) <= vec4<f32>(3.4e38)) {
        return FretVertex(position, point, base.unit, surface, base.instance);
    }
    return base;
}

fn sdf_coverage(distance: f32, aa: f32) -> f32 {
    return clamp(0.5 - distance / aa, 0.0, 1.0);
}

// Keep the correlated ring and box weights exactly representable in binary16
// isolated attachments, matching the CPU rasterizer's coverage precision.
fn ring_coverage(coverage: f32) -> f32 {
    return floor(coverage * 1024.0 + 0.5) / 1024.0;
}

fn inner_contour_coverage(p: vec2<f32>, half_size: vec2<f32>, radii: FretRadii,
                          elliptical: bool, pixel_to_local: mat2x2<f32>) -> f32 {
    if elliptical {
        let contour = fret_padding_contour(p + half_size, half_size * 2.0, radii, pixel_to_local);
        return sdf_coverage(contour.x, contour.y);
    }
    let contour = fret_round_contour(p, half_size, radii.x, pixel_to_local);
    return sdf_coverage(contour.x, contour.y);
}

fn dash_coverage(p: vec2<f32>, size: vec2<f32>, radii: vec4<f32>, widths: vec4<f32>,
                 pixel: f32, aa: f32) -> f32 {
    // Measure clockwise along the straight edges and quarter-circle arcs.
    let quarter = 1.570796327;
    let top_end = size.x - (radii.x + radii.y);
    let right_length = size.y - (radii.y + radii.z);
    let bottom_length = size.x - (radii.z + radii.w);
    let left_length = size.y - (radii.w + radii.x);
    let right_start = top_end + quarter * radii.y;
    let right_end = right_start + right_length;
    let bottom_start = right_end + quarter * radii.z;
    let bottom_end = bottom_start + bottom_length;
    let left_start = bottom_end + quarter * radii.w;
    let left_end = left_start + left_length;
    let perimeter = left_end + quarter * radii.x;
    let edge = abs(p) - size * 0.5;
    let q = edge + fret_corner_radius(p, radii);
    let pos = p + size * 0.5;
    var along: f32;
    if all(q > vec2<f32>(0.0)) {
        let angle = atan2(q.y, q.x);
        if p.y < 0.0 {
            along = select(left_end + angle * radii.x,
                           top_end + (quarter - angle) * radii.y, p.x >= 0.0);
        } else {
            along = select(bottom_end + (quarter - angle) * radii.w,
                           right_end + angle * radii.z, p.x >= 0.0);
        }
    } else if edge.y >= edge.x {
        along = select(bottom_start + clamp(size.x - radii.z - pos.x, 0.0, bottom_length),
                       clamp(pos.x - radii.x, 0.0, top_end), p.y < 0.0);
    } else {
        along = select(left_start + clamp(size.y - radii.w - pos.y, 0.0, left_length),
                       right_start + clamp(pos.y - radii.y, 0.0, right_length), p.x >= 0.0);
    }
    let width = max(max(widths.x, widths.y), max(widths.z, widths.w));
    // WGSL round uses the same nearest-even tie rule as the CPU rasterizer.
    let count = max(round(perimeter / max(6.0 * pixel, 4.0 * width)), 1.0);
    let period = max(perimeter / count, 0.00001);
    let phase = abs(fract(along / period + 0.5) - 0.5);
    return sdf_coverage((phase - 0.3) * period, aa);
}

fn erf7(input: f32) -> f32 {
    let x = clamp(input, -10.0, 10.0) * 1.128379167;
    let xx = x * x;
    let y = x + (0.24295 + (0.03395 + 0.0104 * xx) * xx) * (x * xx);
    return y * inverseSqrt(1.0 + y * y);
}

// Raph Levien's Gaussian-blurred rounded rectangle approximation.
// https://raphlinus.github.io/graphics/2020/04/21/blurred-rounded-rects.html
fn blurred_rounded_rect(p: vec2<f32>, size: vec2<f32>, radii: vec4<f32>, sigma: f32) -> f32 {
    let s = max(sigma * sqrt(2.0), 0.00001);
    let min_edge = min(size.x, size.y);
    let radius = clamp(fret_corner_radius(p, radii), 0.0, 0.5 * min_edge);
    let r0 = min(length(vec2<f32>(radius, 1.15 * s)), 0.5 * min_edge);
    let r1 = min(length(vec2<f32>(radius, 2.0 * s)), 0.5 * min_edge);
    let exponent = 2.0 * r1 / max(r0, 0.00001);
    let scaled = size / (2.0 * s);
    let delta = 1.25 * s * (exp(-scaled.x * scaled.x) - exp(-scaled.y * scaled.y));
    let adjusted = size + vec2<f32>(min(delta, 0.0), -max(delta, 0.0));
    let peak = (max(adjusted.x, adjusted.y) - 0.5 * radius) / (2.0 * s);
    let q = abs(p) - 0.5 * adjusted + r1;
    let positive = max(q, vec2<f32>(0.0));
    let major = max(positive.x, positive.y);
    let minor = min(positive.x, positive.y);
    var outer = major;
    if minor > 0.0 {
        let ratio = minor / major;
        if ratio > 0.0 {
            // Normalize the corner distance so both power bases stay positive.
            outer = major * pow(1.0 + pow(ratio, exponent), 1.0 / exponent);
        }
    }
    let distance = outer + min(max(q.x, q.y), 0.0) - r1;
    return clamp(0.5 * erf7(peak) * (erf7((min_edge + distance) / s) - erf7(distance / s)), 0.0, 1.0);
}

fn outer_shadow_mask(p: vec2<f32>, size: vec2<f32>, radii: vec4<f32>,
                     shadow: vec4<f32>, pixel_to_local: mat2x2<f32>) -> f32 {
    let spread = shadow.w;
    let caster_size = size + 2.0 * spread;
    if any(caster_size <= vec2<f32>(0.0)) { return 0.0; }
    let caster_radii = max(radii + spread, vec4<f32>(0.0));
    let caster_point = p - shadow.xy;
    if shadow.z == 0.0 {
        let contour = fret_round_contour(caster_point, 0.5 * caster_size, caster_radii, pixel_to_local);
        return sdf_coverage(contour.x, contour.y);
    }
    return blurred_rounded_rect(caster_point, caster_size, caster_radii, shadow.z);
}

fn inset_hole_mask(p: vec2<f32>, half_size: vec2<f32>, radii: FretRadii, elliptical: bool,
                   offset: vec2<f32>, spread: vec2<f32>, blur: f32,
                   pixel_to_local: mat2x2<f32>) -> f32 {
    let hole_size = half_size - spread;
    if any(hole_size <= vec2<f32>(0.0)) { return 0.0; }
    let shifted = p - offset;
    let radius_x = max(radii.x - spread.x, vec4<f32>(0.0));
    let radius_y = max(radii.y - spread.y, vec4<f32>(0.0));
    if blur > 0.0 {
        return blurred_rounded_rect(shifted, 2.0 * hole_size, min(radius_x, radius_y), blur);
    }
    if elliptical && any(spread != vec2<f32>(0.0)) {
        let span = vec2<f32>(max(radius_x.x + radius_x.y, radius_x.w + radius_x.z),
                             max(radius_y.x + radius_y.w, radius_y.y + radius_y.z));
        let fit = 2.0 * hole_size / max(span, vec2<f32>(1e-20));
        let scale = min(1.0, min(fit.x, fit.y));
        return inner_contour_coverage(shifted, hole_size, FretRadii(radius_x * scale, radius_y * scale),
                                      true, pixel_to_local);
    }
    return inner_contour_coverage(shifted, hole_size, FretRadii(radius_x, radius_y),
                                  elliptical, pixel_to_local);
}

fn src_over(source: vec4<f32>, destination: vec4<f32>) -> vec4<f32> {
    return source + destination * (1.0 - source.a);
}

fn oklab_to_linear(lab: vec3<f32>) -> vec3<f32> {
    let root = vec3<f32>(
        dot(lab, vec3<f32>(1.0, 0.3963377774, 0.2158037573)),
        dot(lab, vec3<f32>(1.0, -0.1055613458, -0.0638541728)),
        dot(lab, vec3<f32>(1.0, -0.0894841775, -1.2914855480)),
    );
    let lms = root * root * root;
    return vec3<f32>(
        dot(lms, vec3<f32>(4.0767416621, -3.3077115913, 0.2309699292)),
        dot(lms, vec3<f32>(-1.2684380046, 2.6097574011, -0.3413193965)),
        dot(lms, vec3<f32>(-0.0041960863, -0.7034186147, 1.7076147010)),
    );
}

fn gradient_position(params: vec4<f32>, kind: u32, p: vec2<f32>, size: vec2<f32>) -> f32 {
    if kind == 1u {
        let span = max(dot(abs(params.xy), size), 0.00001);
        return 0.5 + dot(p, params.xy) / span;
    }
    let delta = p / size + 0.5 - params.xy;
    if kind == 2u {
        return length(delta / params.zw);
    }
    let local = delta * size;
    if all(local == vec2<f32>(0.0)) { return 0.0; }
    return fract(atan2(local.y, local.x) * 0.15915494309189535 - params.z);
}

fn gradient_offset(base: u32, index: u32) -> f32 {
    return fret_float_word(base + index / 4u)[index % 4u];
}

fn gradient_fill(base: u32, kind: u32, count: u32, space: u32,
                 p: vec2<f32>, size: vec2<f32>) -> vec4<f32> {
    let colors = base + 1u;
    let offsets = colors + count;
    let amount = gradient_position(fret_float_word(base), kind, p, size);
    var color = fret_float_word(colors);
    var left = gradient_offset(offsets, 0u);
    if amount >= left {
        for (var index = 1u; index < count; index += 1u) {
            let right = gradient_offset(offsets, index);
            let next = fret_float_word(colors + index);
            if amount < right {
                color = mix(color, next, (amount - left) / (right - left));
                break;
            }
            color = next;
            left = right;
        }
    }
    if space == 0u || color.a <= 0.0 { return color; }
    let straight = color.rgb / color.a;
    if space == 1u {
        return vec4<f32>(fret_srgb_to_linear(straight) * color.a, color.a);
    }
    return vec4<f32>(oklab_to_linear(straight) * color.a, color.a);
}

fn premultiplied_oklab(color: vec4<f32>) -> vec4<f32> {
    if color.a <= 0.0 { return vec4<f32>(0.0); }
    let rgb = color.rgb / color.a;
    let lms = vec3<f32>(
        dot(rgb, vec3<f32>(0.4122214708, 0.5363325363, 0.0514459929)),
        dot(rgb, vec3<f32>(0.2119034982, 0.6806995451, 0.1073969566)),
        dot(rgb, vec3<f32>(0.0883024619, 0.2817188376, 0.6299787005)),
    );
    let root = pow(max(lms, vec3<f32>(0.0)), vec3<f32>(1.0 / 3.0));
    let lab = vec3<f32>(
        dot(root, vec3<f32>(0.2104542553, 0.7936177850, -0.0040720468)),
        dot(root, vec3<f32>(1.9779984951, -2.4285922050, 0.4505937099)),
        dot(root, vec3<f32>(0.0259040371, 0.7827717662, -0.8086757660)),
    );
    return vec4<f32>(lab * color.a, color.a);
}

fn indexed_gradient_fill(index: u32, p: vec2<f32>, size: vec2<f32>) -> vec4<f32> {
    let header = gradients[index].header;
    let kind = header & 255u;
    let count = (header >> 8u) & 255u;
    if kind > 2u || count < 2u || count > 8u { return vec4<f32>(0.0); }
    let angle = gradients[index].angle;
    let center = gradients[index].center;
    var params = vec4<f32>(center, 0.5, 0.5);
    if kind == 0u {
        params = vec4<f32>(cos(angle), sin(angle), 0.0, 0.0);
    } else if kind == 2u {
        params.z = fract(angle * 0.15915494309189535);
    }
    let amount = gradient_position(params, kind + 1u, p, size);
    var left = 0u;
    var right = 0u;
    var weight = 0.0;
    var offset = gradients[index].positions[0u];
    if amount >= offset {
        for (var stop = 1u; stop < count; stop += 1u) {
            let next = gradients[index].positions[stop];
            right = stop;
            if amount < next {
                weight = (amount - offset) / (next - offset);
                break;
            }
            left = stop;
            offset = next;
        }
    }
    let left_color = gradients[index].colors[left];
    let right_color = gradients[index].colors[right];
    if (header & (1u << 16u)) == 0u { return mix(left_color, right_color, weight); }
    let color = mix(premultiplied_oklab(left_color), premultiplied_oklab(right_color), weight);
    if color.a <= 0.0 { return vec4<f32>(0.0); }
    let rgb = max(oklab_to_linear(color.rgb / color.a), vec3<f32>(0.0));
    return vec4<f32>(rgb * color.a, color.a);
}

@fragment
fn fs_simple(input: FretVertex) -> @location(0) vec4<f32> {
    let word = input.instance;
    let clip = fret_clip_coverage(input, fret_instances[word + 3u].x);
    if clip == 0.0 { discard; }
    let opacity = fret_float_word(word + 2u).z;
    let fill = fret_premultiply(fret_float_word(word + 1u));
    return fret_dither_sdr(fret_target_color(fill * (clip * opacity)), input.position.xy);
}

struct QuadFragment {
    style: vec4<f32>,
    refs: vec4<u32>,
    size: vec2<f32>,
    p: vec2<f32>,
    pixel_to_local: mat2x2<f32>,
    clip: f32,
    simple_scroll: bool,
}

fn quad_fragment(input: FretVertex) -> QuadFragment {
    let word = input.instance;
    var bounds = fret_float_word(word);
    let style = fret_float_word(word + 2u);
    let refs = fret_instances[word + 3u];
    var simple_scroll = false;
    if refs.w != 0u {
        let offset = fret_float_word(fret_aux_record(refs.w));
        bounds = scroll_bounds(word, offset);
        simple_scroll = refs.y == 0u && all(offset == vec4<f32>(0.0));
    }
    let size = bounds.zw;
    let p = input.point - bounds.xy - size * 0.5;
    // Derivatives must run before the clip discard.
    // Taking them on the smooth coordinates keeps both sides of a thin quad from cancelling.
    let pixel_to_local = mat2x2<f32>(dpdx(p), dpdy(p));
    let clip = fret_clip_coverage(input, refs.x);
    return QuadFragment(style, refs, size, p, pixel_to_local, clip, simple_scroll);
}

fn border_side(p: vec2<f32>, half_size: vec2<f32>, widths: vec4<f32>) -> u32 {
    let distances = vec4<f32>(p.x + half_size.x, half_size.x - p.x,
                              p.y + half_size.y, half_size.y - p.y);
    let t = select(vec4<f32>(1e30), distances / max(widths, vec4<f32>(1e-6)), widths > vec4<f32>(0.0));
    var side = 0u;
    for (var candidate = 1u; candidate < 4u; candidate += 1u) {
        if t[candidate] < t[side] { side = candidate; }
    }
    return side;
}

fn quad_color(input: FretVertex, quad: QuadFragment, initial_fill: vec4<f32>) -> vec4<f32> {
    let style = quad.style;
    let refs = quad.refs;
    let flags = bitcast<u32>(style.y);
    let size = quad.size;
    let half_size = size * 0.5;
    let p = quad.p;
    let pixel_to_local = quad.pixel_to_local;
    let clip = quad.clip;
    let has_ring = (flags & RING_FLAG) != 0u;
    if clip == 0.0 && !has_ring { discard; }
    var fill = initial_fill;
    if quad.simple_scroll {
        return fret_dither_sdr(fret_target_color(fill * (clip * style.z)), input.position.xy);
    }
    var border = vec4<f32>(0.0);
    var radii = vec4<f32>(0.0);
    var widths = vec4<f32>(0.0);
    if refs.y != 0u {
        let base = fret_aux_record(refs.y);
        border = fret_premultiply(fret_float_word(base));
        radii = min(fret_float_word(base + 1u), vec4<f32>(min(half_size.x, half_size.y)));
        widths = fret_float_word(base + 2u);
    }
    let contour = fret_round_contour(p, half_size, radii, pixel_to_local);
    let distance = contour.x;
    let aa = contour.y;
    var coverage = sdf_coverage(distance, aa);
    var inner_size = half_size;
    var inner_p = p;
    var inner_radii = FretRadii(radii, radii);
    var inner_coverage = coverage;
    let asymmetric = any(widths != widths.xxxx);
    let elliptical = asymmetric && any(radii > max(widths.xyyx, widths.zzww));
    if any(widths > vec4<f32>(0.0)) {
        inner_size -= 0.5 * (widths.xz + widths.yw);
        inner_p += 0.5 * (widths.yw - widths.xz);
        inner_coverage = 0.0;
        if all(inner_size > vec2<f32>(0.0)) {
            if elliptical {
                // Match FretClip's packed radius deductions. Straight edges keep the exact widths.
                let insets = vec4<f32>(fret_decode_inset(fret_encode_inset(widths.x)),
                                       fret_decode_inset(fret_encode_inset(widths.y)),
                                       fret_decode_inset(fret_encode_inset(widths.z)),
                                       fret_decode_inset(fret_encode_inset(widths.w)));
                inner_radii = fret_padding_radii(inner_size * 2.0, radii, insets);
            } else if asymmetric {
                inner_radii = FretRadii(vec4<f32>(0.0), vec4<f32>(0.0));
            } else {
                inner_radii = fret_padding_radii(inner_size * 2.0, radii, widths);
            }
            inner_coverage = min(inner_contour_coverage(inner_p, inner_size, inner_radii,
                                                        elliptical, pixel_to_local), coverage);
        }
    }
    if has_ring {
        coverage = ring_coverage(coverage);
        inner_coverage = ring_coverage(inner_coverage);
    }
    var inner_weight = inner_coverage;
    var box_weight = coverage;
    var dash = 1.0;
    var padding_box = false;
    var ring = vec4<f32>(0.0);
    var outer = vec4<f32>(0.0);
    var inset = vec4<f32>(0.0);
    if refs.z != 0u {
        let base = fret_aux_record(refs.z);
        let header = fret_instances[base + 1u];
        let packed = header.z;
        let dashed = (packed & DASHED_FLAG) != 0u;
        padding_box = !dashed && (packed & PADDING_BOX_CLIP_FLAG) != 0u;
        let kind = (packed >> 6u) & 3u;
        let stop_count = (packed >> 8u) & 15u;
        if kind != 0u {
            fill = gradient_fill(base + 2u, kind, stop_count, (packed >> 12u) & 3u, p, size);
        }
        if dashed && coverage > inner_coverage {
            let pixel = max(length(pixel_to_local[0]), length(pixel_to_local[1]));
            dash = dash_coverage(p, size, radii, widths, pixel, aa);
        }
        if has_ring && !fret_outside_clip(input, fret_viewport_clip()) {
            let offset = bitcast<f32>(header.y);
            let width = bitcast<f32>(header.x);
            let far_edge = ring_coverage(sdf_coverage(distance - (offset + width), aa));
            let near_edge = ring_coverage(sdf_coverage(distance - offset, aa));
            let ring_color = fret_float_word(base);
            ring = ring_color * (far_edge - near_edge);
            // Subtract the ring's overlap with each contour before partitioning into
            // fill and border bands. Coincident AA edges share the same samples.
            let inner_overlap = min(inner_coverage, far_edge) - min(inner_coverage, near_edge);
            let box_overlap = min(coverage, far_edge) - min(coverage, near_edge);
            inner_weight -= ring_color.a * inner_overlap;
            box_weight -= ring_color.a * box_overlap;
        }
        let shadow_count = (packed >> 2u) & 15u;
        let inset_mask = (packed >> 16u) & 255u;
        let anisotropic_mask = packed >> 24u;
        let shadow_base = base + 2u + header.w;
        if (packed & PER_SIDE_BORDER_COLOR_FLAG) != 0u && box_weight > inner_weight {
            let color_base = shadow_base + shadow_count * 2u;
            border = fret_float_word(color_base + border_side(p, half_size, widths));
        }
        for (var index = 0u; index < shadow_count; index += 1u) {
            let address = shadow_base + index * 2u;
            let shadow_color = fret_float_word(address);
            if shadow_color.a <= 0.0 { continue; }
            let shadow = fret_float_word(address + 1u);
            if (inset_mask & (1u << index)) == 0u {
                let weight = outer_shadow_mask(p, size, radii, shadow, pixel_to_local);
                outer = src_over(shadow_color * weight, outer);
            } else if inner_coverage > 0.0 {
                let anisotropic = (anisotropic_mask & (1u << index)) != 0u;
                let blur = select(shadow.z, 0.0, anisotropic);
                let spread = vec2<f32>(shadow.w, select(shadow.w, shadow.z, anisotropic));
                let hole = inset_hole_mask(inner_p, inner_size, inner_radii, elliptical || anisotropic,
                                           shadow.xy, spread, blur, pixel_to_local);
                var weight = 1.0 - hole;
                if blur == 0.0 {
                    weight = max(inner_coverage - hole, 0.0) / inner_coverage;
                }
                inset = src_over(shadow_color * weight, inset);
            }
        }
    }
    let band = max(box_weight - inner_weight, 0.0);
    let border_coverage = band * dash;
    let inner_fill = src_over(inset, fill) * inner_weight;
    var color = inner_fill + border * border_coverage;
    if !padding_box {
        color = inner_fill + src_over(border, fill) * border_coverage + fill * (band - border_coverage);
    }
    color += outer * max(1.0 - color.a - ring.a, 0.0);
    // Fade the entire quad after blending its premultiplied paint layers.
    return fret_dither_sdr(fret_target_color((ring + color * clip) * style.z), input.position.xy);
}

@fragment
fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
    let fill = fret_premultiply(fret_float_word(input.instance + 1u));
    return quad_color(input, quad_fragment(input), fill);
}

@fragment
fn fs_gradient(input: FretVertex) -> @location(0) vec4<f32> {
    let quad = quad_fragment(input);
    let index = fret_instances[input.instance + 1u].x;
    let fill = indexed_gradient_fill(index, quad.p, quad.size);
    return quad_color(input, quad, fill);
}
