// Degree reduction follows the pixel-error budgeting of Wang's formula, as used in
// Skia's src/gpu/tessellate/WangsFormula.h. Here the third difference, rather than
// the second difference, controls the cubic-to-quadratic bound. Matching both
// endpoints and the midpoint leaves d*t*(t-0.5)*(t-1), where d is the cubic coefficient.
// Its maximum norm is |d|*sqrt(3)/36. Equal-parameter subdivision divides d by n^3.
// Quadratic distance minimizes |Q(t)-p|^2 using the cubic stationarity equation
// (see Inigo Quilez, https://iquilezles.org/articles/distfunctions2d/).

const CURVE_ERROR: f32 = 0.04811252243;
const CURVE_TOLERANCE: f32 = 0.03125;
const CURVE_MAX_PIECES: f32 = 64.0;

struct CurvePoints {
    start: vec2<f32>,
    first: vec2<f32>,
    second: vec2<f32>,
    end: vec2<f32>,
}

fn curve_eval(points: CurvePoints, fraction: f32) -> vec2<f32> {
    let left = mix(points.start, points.first, fraction);
    let middle = mix(points.first, points.second, fraction);
    let right = mix(points.second, points.end, fraction);
    return mix(mix(left, middle, fraction), mix(middle, right, fraction), fraction);
}

fn curve_stationary(coefficients: vec4<f32>, fraction: f32) -> f32 {
    return ((coefficients.x * fraction + coefficients.y) * fraction + coefficients.z) * fraction
        + coefficients.w;
}

fn curve_extrema(coefficients: vec4<f32>) -> vec2<f32> {
    let leading = coefficients.x;
    let middle = coefficients.y;
    let constant = coefficients.z;
    let discriminant = middle * middle - 3.0 * leading * constant;
    if leading <= 0.0 || discriminant <= 0.0 {
        return vec2<f32>(0.0);
    }
    let root = sqrt(discriminant);
    let stable = -middle - select(-root, root, middle >= 0.0);
    let first = stable / (3.0 * leading);
    let second = constant / stable;
    return clamp(vec2<f32>(min(first, second), max(first, second)), vec2<f32>(0.0), vec2<f32>(1.0));
}

fn curve_quadratic_distance(start: vec2<f32>, control: vec2<f32>, end: vec2<f32>) -> f32 {
    let linear = 2.0 * (control - start);
    let quadratic = (end - control) - (control - start);
    let extent = max(abs(start), max(abs(linear), abs(quadratic)));
    let scale = max(max(extent.x, extent.y), 1e-12);
    let origin = start / scale;
    let normalized_linear = linear / scale;
    let normalized_quadratic = quadratic / scale;
    let coefficients = vec4<f32>(
        2.0 * dot(normalized_quadratic, normalized_quadratic),
        3.0 * dot(normalized_quadratic, normalized_linear),
        dot(normalized_linear, normalized_linear) + 2.0 * dot(normalized_quadratic, origin),
        dot(normalized_linear, origin),
    );
    let extrema = curve_extrema(coefficients);
    let cuts = vec4<f32>(0.0, extrema, 1.0);
    let finish = end / scale;
    var best = min(dot(origin, origin), dot(finish, finish));
    for (var interval = 0u; interval < 3u; interval += 1u) {
        var low = cuts[interval];
        var high = cuts[interval + 1u];
        if low >= high || curve_stationary(coefficients, low) > 0.0
            || curve_stationary(coefficients, high) < 0.0 {
            continue;
        }
        // Between consecutive extrema the stationarity polynomial is monotonic.
        // Only negative-to-positive crossings can minimize squared distance.
        for (var refinement = 0u; refinement < 22u; refinement += 1u) {
            let fraction = (low + high) * 0.5;
            if curve_stationary(coefficients, fraction) < 0.0 {
                low = fraction;
            } else {
                high = fraction;
            }
        }
        let fraction = (low + high) * 0.5;
        let nearest = origin + fraction * (normalized_linear + fraction * normalized_quadratic);
        best = min(best, dot(nearest, nearest));
    }
    return sqrt(best) * scale;
}

fn curve_tangent(endpoint: vec2<f32>, near: vec2<f32>, far: vec2<f32>, other: vec2<f32>) -> vec2<f32> {
    var tangent = near - endpoint;
    if all(tangent == vec2<f32>(0.0)) {
        tangent = far - endpoint;
    }
    if all(tangent == vec2<f32>(0.0)) {
        tangent = other - endpoint;
    }
    let extent = max(abs(tangent.x), abs(tangent.y));
    if extent == 0.0 { return vec2<f32>(0.0); }
    return normalize(tangent / extent);
}

fn curve_cap(distance: f32, endpoint: vec2<f32>, tangent: vec2<f32>, radius: f32, cap: u32) -> f32 {
    if all(tangent == vec2<f32>(0.0)) { return distance; }
    let outside = dot(endpoint, tangent);
    if outside <= 0.0 {
        return max(distance, outside - select(0.0, radius, cap == 2u));
    }
    let across = abs(dot(endpoint, vec2<f32>(tangent.y, -tangent.x))) - radius;
    let far = outside - select(0.0, radius, cap == 2u);
    return length(max(vec2<f32>(far, across), vec2<f32>(0.0))) + min(max(far, across), 0.0);
}

fn curve_distance(points: CurvePoints, radius: f32, cap: u32, scale: f32) -> f32 {
    let third_difference = (points.end - points.start) + 3.0 * (points.first - points.second);
    let estimate = pow(CURVE_ERROR * length(third_difference) * scale / CURVE_TOLERANCE, 1.0 / 3.0);
    let pieces = u32(clamp(ceil(estimate), 1.0, CURVE_MAX_PIECES));
    let spacing = 1.0 / f32(pieces);
    var best = 3.402823e38;
    var start = points.start;
    for (var piece = 0u; piece < pieces; piece += 1u) {
        let end = curve_eval(points, f32(piece + 1u) * spacing);
        let mid = curve_eval(points, (f32(piece) + 0.5) * spacing);
        let control = 2.0 * mid - mix(start, end, 0.5);
        let lower = min(min(start, control), end);
        let upper = max(max(start, control), end);
        if cap == 0u && length(max(max(lower, -upper), vec2<f32>(0.0))) - radius > best {
            start = end;
            continue;
        }
        var distance = curve_quadratic_distance(start, control, end) - radius;
        if cap != 0u {
            if piece == 0u {
                distance = curve_cap(distance, points.start,
                    curve_tangent(points.start, points.first, points.second, points.end), radius, cap);
            }
            if piece + 1u == pieces {
                distance = curve_cap(distance, points.end,
                    curve_tangent(points.end, points.second, points.first, points.start), radius, cap);
            }
        }
        best = min(best, distance);
        start = end;
    }
    return best;
}

fn curve_join_distance(outline: CurvePoints) -> f32 {
    let points = array(outline.start, outline.first, outline.second, outline.end);
    var best = 3.402823e38;
    var positive = true;
    var negative = true;
    for (var index = 0u; index < 4u; index += 1u) {
        let start = points[index];
        let end = points[(index + 1u) % 4u];
        let edge = end - start;
        let size = dot(edge, edge);
        if size > 0.0 {
            let nearest = start + edge * clamp(-dot(start, edge) / size, 0.0, 1.0);
            best = min(best, dot(nearest, nearest));
        }
        let side = start.x * end.y - start.y * end.x;
        positive = positive && side >= 0.0;
        negative = negative && side <= 0.0;
    }
    return sqrt(best) * select(1.0, -1.0, positive || negative);
}

fn curve_half_color(word: u32) -> f32 {
    let sign = (word & 0x8000u) << 16u;
    let exponent = (word >> 10u) & 31u;
    let fraction = word & 1023u;
    if exponent == 0u {
        return bitcast<f32>(sign | 0x33800000u) * f32(fraction);
    }
    return bitcast<f32>(sign | ((exponent + 112u) << 23u) | (fraction << 13u));
}

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> FretVertex {
    return fret_quad_vertex(vertex, instance, 0.0);
}

@fragment
fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
    let item = fret_instances[input.instance];
    let clip = fret_clip_coverage(input, item.clip);
    let first_pair = fret_material_payload_vec4(item, 0u);
    let second_pair = fret_material_payload_vec4(item, 1u);
    let stroke = item.payload[2u];
    let points = CurvePoints(first_pair.xy - input.point, first_pair.zw - input.point,
        second_pair.xy - input.point, second_pair.zw - input.point);
    let dx = dpdx(input.point);
    let dy = dpdy(input.point);
    // The largest singular value of the inverse local-to-pixel transform bounds the AA fringe.
    let footprint = mat2x2<f32>(dx, dy);
    let span = vec2<f32>(dot(dx, dx), dot(dy, dy));
    let shear = dot(dx, dy);
    let trace = span.x + span.y;
    let spread = length(vec2<f32>(span.x - span.y, 2.0 * shear));
    let pixel = max(sqrt(0.5 * (trace + spread)), 1e-5);
    let area = max(abs(determinant(footprint)), 1e-10);
    let cap = stroke.y;
    var distance: f32;
    if cap == 3u {
        distance = curve_join_distance(points);
    } else {
        distance = curve_distance(points, bitcast<f32>(stroke.x), cap, pixel / area);
    }
    let gradient = length(vec2<f32>(dpdx(distance), dpdy(distance)));
    let min_pixel = min(pixel, max(area / pixel, 1e-5));
    let aa = clamp(gradient, min_pixel, pixel);
    let coverage = clamp(0.5 - distance / aa, 0.0, 1.0) * clip * fret_material_opacity(item);
    let color = vec4<f32>(curve_half_color(stroke.z), curve_half_color(stroke.z >> 16u),
        curve_half_color(stroke.w), curve_half_color(stroke.w >> 16u));
    return fret_target_color(fret_premultiply(color) * coverage);
}
