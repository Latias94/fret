const SIMPLE_PRIMITIVE_FLAG: u32 = 1u;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> QuadVertex {
    let sigma = instances[instance].params[4].x;
    return quad_vertex(vertex, instance, 3.0 * max(sigma, 0.0));
}

fn corner_at(p: vec2<f32>, radii: vec4<f32>) -> f32 {
    return select(select(radii.x, radii.y, p.x >= 0.0),
                  select(radii.w, radii.z, p.x >= 0.0), p.y >= 0.0);
}

fn rounded_rect_distance(p: vec2<f32>, half_size: vec2<f32>, radii: vec4<f32>) -> f32 {
    let radius = clamp(corner_at(p, radii), 0.0, min(half_size.x, half_size.y));
    let q = abs(p) - half_size + radius;
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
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

@fragment
fn fs_main(input: QuadVertex) -> @location(0) vec4<f32> {
    let item = instances[input.instance];
    let dxy = fwidth(input.point);
    if outside_clip(input, item.clip_rect) { discard; }
    let fill = premultiply(item.params[0]);
    if (bitcast<u32>(item.params[4].y) & SIMPLE_PRIMITIVE_FLAG) != 0u {
        return target_color(fill);
    }
    let size = item.bounds.zw;
    let p = input.point - item.bounds.xy - size * 0.5;
    let radii = item.params[2];
    let distance = rounded_rect_distance(p, size * 0.5, radii);
    let aa = max(max(dxy.x, dxy.y), 0.00001);
    let coverage = clamp(0.5 - distance / aa, 0.0, 1.0);
    let border = premultiply(item.params[1]);
    let widths = max(item.params[3], vec4<f32>(0.0));
    var color = fill * coverage;
    if border.a > 0.0 && any(widths > vec4<f32>(0.0)) {
        let lo = widths.xz;
        let hi = size - widths.yw;
        var inner_coverage = 0.0;
        if all(hi > lo) {
            let inner_radii = max(radii - vec4<f32>(max(widths.x, widths.z), max(widths.y, widths.z),
                                                   max(widths.y, widths.w), max(widths.x, widths.w)), vec4<f32>(0.0));
            let inner_p = input.point - item.bounds.xy - 0.5 * (lo + hi);
            let inner = rounded_rect_distance(inner_p, 0.5 * (hi - lo), inner_radii);
            inner_coverage = clamp(0.5 - inner / aa, 0.0, coverage);
        }
        color = (border + fill * (1.0 - border.a)) * (coverage - inner_coverage) + fill * inner_coverage;
    }
    let blur = item.params[4].x;
    if blur != 0.0 {
        let blurred = blurred_rounded_rect(p, size, radii, abs(blur));
        let shadow_alpha = 0.5 * item.params[4].z;
        if blur > 0.0 {
            color.a += (1.0 - color.a) * blurred * shadow_alpha;
        } else {
            let shadow = (1.0 - blurred) * shadow_alpha * coverage;
            color = vec4<f32>(color.rgb * (1.0 - shadow), color.a + (1.0 - color.a) * shadow);
        }
    }
    return target_color(color);
}
