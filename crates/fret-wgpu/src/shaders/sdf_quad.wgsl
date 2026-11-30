const SIMPLE_PRIMITIVE_FLAG: u32 = 1u;
const DECORATED_OUTSET_FLAG: u32 = 2u;
const RING_FLAG: u32 = 4u;
const PROJECTED_AA_FLAG: u32 = 8u;
const DASHED_FLAG: u32 = 1u;
const GRADIENT_FLAG: u32 = 2u;
const STYLED_SHADOW_FLAG: u32 = 4u;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> QuadVertex {
    let style = instances[instance].params[4];
    let flags = bitcast<u32>(style.y);
    var pad = style.w;
    if (flags & DECORATED_OUTSET_FLAG) != 0u {
        pad += 1.5 / max(globals.scale_factor, 0.00001);
    }
    let base = quad_vertex(vertex, instance, pad);
    if (flags & PROJECTED_AA_FLAG) != 0u {
        return pad_projected_vertex(base);
    }
    return base;
}

fn pad_projected_vertex(base: QuadVertex) -> QuadVertex {
    let w = base.position.w;
    if w <= 0.0 { return base; }
    let axis_x = globals.view_proj * globals.local_transform[0];
    let axis_y = globals.view_proj * globals.local_transform[1];
    let ndc = base.position.xy / w;
    let pixel_scale = globals.attachment_size * 0.5;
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
    let point = base.point + step * (w / factor);
    let surface = globals.local_transform * vec4<f32>(point, 0.0, 1.0);
    let position = globals.view_proj * surface;
    if position.w > 0.0 && all(abs(position) <= vec4<f32>(3.4e38)) {
        return QuadVertex(position, point, base.unit, surface, base.instance);
    }
    return base;
}

fn corner_at(p: vec2<f32>, radii: vec4<f32>) -> f32 {
    return select(select(radii.x, radii.y, p.x >= 0.0),
                  select(radii.w, radii.z, p.x >= 0.0), p.y >= 0.0);
}

// Returns the signed distance and the local normal's footprint in one screen pixel.
fn rounded_rect_contour(p: vec2<f32>, half_size: vec2<f32>, radii: vec4<f32>,
                        pixel_to_local: mat2x2<f32>) -> vec2<f32> {
    let radius = clamp(corner_at(p, radii), 0.0, min(half_size.x, half_size.y));
    let q = abs(p) - half_size + radius;
    let outside = max(q, vec2<f32>(0.0));
    let outer_distance = length(outside);
    let distance = outer_distance + min(max(q.x, q.y), 0.0) - radius;
    var normal = select(vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), q.x > q.y);
    if outer_distance > 0.0 {
        normal = outside / outer_distance;
    }
    normal *= select(vec2<f32>(-1.0), vec2<f32>(1.0), p >= vec2<f32>(0.0));
    let aa = max(length(normal * pixel_to_local), 0.00001);
    return vec2<f32>(distance, aa);
}

fn sdf_coverage(distance: f32, aa: f32) -> f32 {
    return clamp(0.5 - distance / aa, 0.0, 1.0);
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
    let q = edge + corner_at(p, radii);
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
    let radius = clamp(corner_at(p, radii), 0.0, 0.5 * min_edge);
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

fn styled_shadow_mask(p: vec2<f32>, size: vec2<f32>, radii: vec4<f32>, blur: f32,
                      shift: vec3<f32>, pixel_to_local: mat2x2<f32>) -> f32 {
    let spread = select(shift.z, -shift.z, blur < 0.0);
    let caster_size = size + 2.0 * spread;
    if any(caster_size <= vec2<f32>(0.0)) { return 0.0; }
    let caster_radii = max(radii + spread, vec4<f32>(0.0));
    let caster_point = p - shift.xy;
    if blur == 0.0 {
        let contour = rounded_rect_contour(caster_point, 0.5 * caster_size, caster_radii, pixel_to_local);
        return sdf_coverage(contour.x, contour.y);
    }
    return blurred_rounded_rect(caster_point, caster_size, caster_radii, abs(blur));
}

@fragment
fn fs_main(input: QuadVertex) -> @location(0) vec4<f32> {
    let item = instances[input.instance];
    let style = item.params[4];
    let flags = bitcast<u32>(style.y);
    let simple = (flags & SIMPLE_PRIMITIVE_FLAG) != 0u;
    let size = item.bounds.zw;
    let half_size = size * 0.5;
    let p = input.point - item.bounds.xy - half_size;
    let radii = min(item.params[2], vec4<f32>(min(half_size.x, half_size.y)));
    // Derivatives must run before the clip discard or simple-path return.
    // Taking them on the smooth coordinates keeps both sides of a thin quad from cancelling.
    let pixel_to_local = mat2x2<f32>(dpdx(p), dpdy(p));
    let clip = clip_coverage(input, item);
    let has_ring = (flags & RING_FLAG) != 0u;
    if clip == 0.0 && !has_ring { discard; }
    var fill = premultiply(item.params[0]);
    if simple {
        return target_color(fill * (clip * style.z));
    }
    let contour = rounded_rect_contour(p, half_size, radii, pixel_to_local);
    let distance = contour.x;
    let aa = contour.y;
    let coverage = sdf_coverage(distance, aa);
    let border = premultiply(item.params[1]);
    let widths = item.params[3];
    var inner_size = half_size;
    var inner_p = p;
    var inner_radii = radii;
    var inner_coverage = coverage;
    if any(widths > vec4<f32>(0.0)) {
        inner_size -= 0.5 * (widths.xz + widths.yw);
        inner_p += 0.5 * (widths.yw - widths.xz);
        inner_radii -= vec4<f32>(max(widths.x, widths.z), max(widths.y, widths.z),
                                 max(widths.y, widths.w), max(widths.x, widths.w));
        inner_coverage = 0.0;
        if all(inner_size > vec2<f32>(0.0)) {
            let inner = rounded_rect_contour(inner_p, inner_size, inner_radii, pixel_to_local);
            inner_coverage = min(sdf_coverage(inner.x, inner.y), coverage);
        }
    }
    let blur = style.x;
    var border_coverage = coverage - inner_coverage;
    var rim = vec4<f32>(0.0);
    var ring = vec4<f32>(0.0);
    var shadow_color = vec4<f32>(0.0, 0.0, 0.0, 0.5);
    var caster = 0.0;
    var shadow_extent = max(blur, 0.0);
    var contact_occluded = 0.0;
    var default_shadow = blur != 0.0;
    let pixel = 1.0 / max(globals.scale_factor, 0.00001);
    if item.auxiliary.y != 0u {
        let decoration = instances[item.auxiliary.y];
        let geometry = decoration.params[3];
        let shadow = decoration.params[4];
        let features = u32(shadow.w);
        if (features & GRADIENT_FLAG) != 0u {
            let direction = geometry.xy;
            let span = max(dot(abs(direction), size), 0.00001);
            let amount = clamp(0.5 + dot(p, direction) / span, 0.0, 1.0);
            fill = mix(decoration.params[1], decoration.params[2], amount);
        }
        if (features & DASHED_FLAG) != 0u && border_coverage > 0.0 {
            border_coverage *= dash_coverage(p, size, radii, widths, pixel, aa);
        }
        if decoration.bounds.a > 0.0 && inner_coverage > 0.0 {
            // A copy shifted down by one pixel leaves the top inner contour uncovered.
            let shifted = inner_p - vec2<f32>(0.0, pixel);
            let contour = rounded_rect_contour(shifted, inner_size, inner_radii, pixel_to_local);
            let mask = sdf_coverage(contour.x, contour.y);
            let weight = max(inner_coverage - mask, 0.0);
            let rim_color = decoration.bounds;
            rim = (rim_color - fill * rim_color.a) * weight;
        }
        if has_ring && !outside_clip(input, vec4<f32>(vec2<f32>(0.0), globals.viewport_size / globals.scale_factor)) {
            let outer_edge = geometry.w + geometry.z;
            let outer = sdf_coverage(distance - outer_edge, aa);
            let gap = sdf_coverage(distance - geometry.w, aa);
            ring = decoration.clip_rect * (outer - gap);
            let contact_end = sdf_coverage(distance - min(pixel, outer_edge), aa);
            contact_occluded = decoration.clip_rect.a * max(contact_end - gap, 0.0);
        }
        if (features & STYLED_SHADOW_FLAG) != 0u {
            default_shadow = false;
            shadow_color = decoration.params[0];
            caster = styled_shadow_mask(p, size, radii, blur, shadow.xyz, pixel_to_local);
            shadow_extent = max(shadow_extent, max(max(abs(shadow.x), abs(shadow.y)), abs(shadow.z)));
        }
    }
    if default_shadow {
        caster = blurred_rounded_rect(p, size, radii, abs(blur));
    }
    // The fill, border, contact band and ring partition the covered area at each edge.
    var color = fill * inner_coverage + border * border_coverage + rim;
    if blur < 0.0 {
        let inset = shadow_color * (1.0 - caster);
        color = inset * coverage + color * (1.0 - inset.a);
    } else if shadow_extent > 0.0 {
        let contact = sdf_coverage(distance - pixel, aa) - coverage;
        let strength = clamp(shadow_extent / pixel, 0.0, 1.0) * shadow_color.a;
        color.a += strength * max(contact - contact_occluded, 0.0);
        let exposed = max(1.0 - color.a - ring.a, 0.0);
        color += shadow_color * (caster * exposed);
    }
    // Fade the entire quad after blending its premultiplied paint layers.
    return target_color((ring + color * clip) * style.z);
}
