const NO_AUX: u32 = 0xffffffffu;
const TAU: f32 = 6.283185307179586;

const QUAD: u32 = 1u;
const SPRITE: u32 = 2u;
const EXTERNAL_TEXTURE: u32 = 3u;
const MASK: u32 = 4u;
const COLOR_GLYPH: u32 = 5u;
const COLOR_GLYPH_TINT: u32 = 6u;
const LAYER: u32 = 7u;
const BLUR: u32 = 8u;
const BACKDROP: u32 = 9u;

struct Globals {
    target_origin: vec2<f32>,
    inv_target_extent: vec2<f32>,
    scale: f32,
    first_instance: u32,
    auxiliary_base_word: u32,
    texture_alpha_mode: u32,
}

@group(0) @binding(0) var<uniform> globals: Globals;
@group(0) @binding(1) var<storage, read> words: array<vec4<u32>>;
@group(0) @binding(2) var image: texture_2d<f32>;
@group(0) @binding(3) var secondary_image: texture_2d<f32>;
@group(0) @binding(4) var image_sampler: sampler;

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) world: vec2<f32>,
    @location(2) @interpolate(flat) word: u32,
}

fn floats(index: u32) -> vec4<f32> {
    return bitcast<vec4<f32>>(words[index]);
}

@vertex
fn packet_vs(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> Vertex {
    let word = (globals.first_instance + instance) * 8u;
    let unit = vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u));
    let bounds = floats(word);
    let x = floats(word + 4u);
    let y = floats(word + 5u);
    let pad = vec2<f32>(x.w, y.w);
    let local = bounds.xy - pad + unit * (bounds.zw + 2.0 * pad);
    let position = vec3<f32>(local, 1.0);
    let world = vec2<f32>(dot(x.xyz, position), dot(y.xyz, position));
    let clip = (world * globals.scale - globals.target_origin) * globals.inv_target_extent;
    return Vertex(vec4<f32>(2.0 * clip.x - 1.0, 1.0 - 2.0 * clip.y, 0.0, 1.0), local, world, word);
}

fn premultiply(color: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(color.rgb * color.a, color.a);
}

fn over(source: vec4<f32>, dest: vec4<f32>) -> vec4<f32> {
    return source + dest * (1.0 - source.a);
}

fn sdf_coverage(contour: vec2<f32>) -> f32 {
    return clamp(0.5 - contour.x / max(contour.y, 0.00001), 0.0, 1.0);
}

fn corner(p: vec2<f32>, radii: vec4<f32>) -> f32 {
    return select(select(radii.x, radii.y, p.x >= 0.0), select(radii.w, radii.z, p.x >= 0.0), p.y >= 0.0);
}

fn round_contour(p: vec2<f32>, half_size: vec2<f32>, radii: vec4<f32>, footprint: mat2x2<f32>) -> vec2<f32> {
    let radius = clamp(corner(p, radii), 0.0, min(half_size.x, half_size.y));
    let q = abs(p) - half_size + radius;
    let outside = max(q, vec2<f32>(0.0));
    let distance = length(outside);
    var normal = select(vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), q.x > q.y);
    if distance > 0.0 { normal = outside / distance; }
    normal *= select(vec2<f32>(-1.0), vec2<f32>(1.0), p >= vec2<f32>(0.0));
    return vec2<f32>(distance + min(max(q.x, q.y), 0.0) - radius, length(normal * footprint));
}

struct Radii {
    x: vec4<f32>,
    y: vec4<f32>,
}

fn fit_radii(size: vec2<f32>, rx: vec4<f32>, ry: vec4<f32>) -> Radii {
    let span = vec2<f32>(max(rx.x + rx.y, rx.z + rx.w), max(ry.x + ry.w, ry.y + ry.z));
    let ratio = size / max(span, vec2<f32>(1e-20));
    let scale = min(1.0, min(ratio.x, ratio.y));
    return Radii(rx * scale, ry * scale);
}

fn padding_radii(size: vec2<f32>, radii: vec4<f32>, widths: vec4<f32>) -> Radii {
    return fit_radii(size, max(radii - widths.xyyx, vec4<f32>(0.0)), max(radii - widths.zzww, vec4<f32>(0.0)));
}

fn ellipse_contour(p: vec2<f32>, half_size: vec2<f32>, radii: Radii, footprint: mat2x2<f32>) -> vec2<f32> {
    let near = p + half_size;
    let far = half_size - p;
    let dx = vec4<f32>(near.x, far.x, far.x, near.x);
    let dy = vec4<f32>(near.y, near.y, far.y, far.y);
    var result = round_contour(p, half_size, vec4<f32>(0.0), footprint);
    for (var i = 0u; i < 4u; i += 1u) {
        let radius = vec2<f32>(radii.x[i], radii.y[i]);
        let q = radius - vec2<f32>(dx[i], dy[i]);
        if all(radius > vec2<f32>(0.0)) && all(q > vec2<f32>(0.0)) {
            // Scale by the shorter radius so thin corners retain finite normals.
            let shortest = min(radius.x, radius.y);
            let weights = shortest / radius;
            let scaled = q * weights;
            let span = max(max(scaled.x, scaled.y), 1e-20);
            let direction = scaled / span;
            let len = length(direction);
            let gradient = direction * weights;
            let magnitude = max(length(gradient), 1e-20);
            let distance = (span * len - shortest) * len / magnitude;
            if distance > result.x {
                let side = vec2<f32>(select(-1.0, 1.0, i == 1u || i == 2u), select(-1.0, 1.0, i >= 2u));
                result = vec2<f32>(distance, length((gradient / magnitude) * side * footprint));
            }
        }
    }
    return result;
}

fn decode_widths(insets: vec2<u32>) -> vec4<f32> {
    return vec4<f32>(unpack2x16float(insets.x), unpack2x16float(insets.y));
}

fn clip_coverage(world: vec2<f32>, world_footprint: mat2x2<f32>, head: u32) -> f32 {
    var coverage = 1.0;
    for (var node = head; node != NO_AUX; ) {
        let base = globals.auxiliary_base_word + node;
        let x = floats(base).xyz;
        let y = floats(base + 1u).xyz;
        let bounds = floats(base + 2u);
        let radii = floats(base + 3u);
        let info = words[base + 4u];
        let planes = words[base + 5u].x;
        let position = vec3<f32>(world, 1.0);
        let local = vec2<f32>(dot(x, position), dot(y, position));
        let footprint = mat2x2<f32>(vec2<f32>(x.x, y.x), vec2<f32>(x.y, y.y)) * world_footprint;
        if planes > 0u {
            for (var i = 0u; i < planes; i += 1u) {
                let plane = floats(base + 6u + i).xyz;
                let distance = dot(plane.xy, local) + plane.z;
                coverage = min(coverage, sdf_coverage(vec2<f32>(distance, length(plane.xy * footprint))));
            }
        } else {
            let half_size = 0.5 * bounds.zw;
            let point = local - bounds.xy - half_size;
            if (info.y & 3u) == 3u {
                var contour = round_contour(point, half_size, radii, footprint);
                if (info.y & 4u) != 0u {
                    contour = ellipse_contour(point, half_size, padding_radii(bounds.zw, radii, decode_widths(info.zw)), footprint);
                }
                coverage = min(coverage, sdf_coverage(contour));
            } else {
                if (info.y & 1u) != 0u {
                    coverage = min(coverage, sdf_coverage(vec2<f32>(abs(point.x) - half_size.x, length(vec2<f32>(footprint[0].x, footprint[1].x)))));
                }
                if (info.y & 2u) != 0u {
                    coverage = min(coverage, sdf_coverage(vec2<f32>(abs(point.y) - half_size.y, length(vec2<f32>(footprint[0].y, footprint[1].y)))));
                }
            }
        }
        if coverage == 0.0 { break; }
        node = info.x;
    }
    return coverage;
}

fn srgb_to_linear(srgb: vec3<f32>) -> vec3<f32> {
    return select(srgb / 12.92, pow(max((srgb + 0.055) / 1.055, vec3<f32>(0.0)), vec3<f32>(2.4)), srgb > vec3<f32>(0.04045));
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

fn gradient_fill(base: u32, kind: u32, count: u32, space: u32, p: vec2<f32>, size: vec2<f32>) -> vec4<f32> {
    let args = floats(base + 3u);
    let delta = p / size + 0.5 - args.xy;
    var amount: f32;
    if kind == 1u {
        amount = 0.5 + dot(p, args.xy) / max(dot(abs(args.xy), size), 0.00001);
    } else if kind == 2u {
        amount = length(delta / args.zw);
    } else {
        let local = delta * size;
        amount = 0.0;
        if any(local != vec2<f32>(0.0)) { amount = fract(atan2(local.y, local.x) / TAU - args.z); }
    }
    let first = base + 5u;
    var color = floats(first);
    var start = floats(first + 1u).x;
    if amount >= start {
        for (var i = 1u; i < count; i += 1u) {
            let next = floats(first + 2u * i);
            let stop = floats(first + 2u * i + 1u).x;
            if amount < stop {
                color = mix(color, next, (amount - start) / (stop - start));
                break;
            }
            color = next;
            start = stop;
        }
    }
    if color.a <= 0.0 || space == 0u { return color; }
    var rgb = color.rgb / color.a;
    if space == 1u { rgb = srgb_to_linear(rgb); }
    else { rgb = oklab_to_linear(rgb); }
    return vec4<f32>(rgb * color.a, color.a);
}

fn dash_coverage(p: vec2<f32>, size: vec2<f32>, radii: vec4<f32>, widths: vec4<f32>, pixel: f32, aa: f32) -> f32 {
    let quarter = 0.25 * TAU;
    let top_end = size.x - radii.x - radii.y;
    let right_length = size.y - radii.y - radii.z;
    let bottom_length = size.x - radii.z - radii.w;
    let left_length = size.y - radii.w - radii.x;
    let right_start = top_end + quarter * radii.y;
    let right_end = right_start + right_length;
    let bottom_start = right_end + quarter * radii.z;
    let bottom_end = bottom_start + bottom_length;
    let left_start = bottom_end + quarter * radii.w;
    let left_end = left_start + left_length;
    let perimeter = left_end + quarter * radii.x;
    let edge = abs(p) - size * 0.5;
    let q = edge + corner(p, radii);
    let pos = p + size * 0.5;
    var along: f32;
    if all(q > vec2<f32>(0.0)) {
        let angle = atan2(q.y, q.x);
        if p.y < 0.0 {
            along = select(left_end + angle * radii.x, top_end + (quarter - angle) * radii.y, p.x >= 0.0);
        } else {
            along = select(bottom_end + (quarter - angle) * radii.w, right_end + angle * radii.z, p.x >= 0.0);
        }
    } else if edge.y >= edge.x {
        along = select(bottom_start + clamp(size.x - radii.z - pos.x, 0.0, bottom_length), clamp(pos.x - radii.x, 0.0, top_end), p.y < 0.0);
    } else {
        along = select(left_start + clamp(size.y - radii.w - pos.y, 0.0, left_length), right_start + clamp(pos.y - radii.y, 0.0, right_length), p.x >= 0.0);
    }
    let width = max(max(widths.x, widths.y), max(widths.z, widths.w));
    let count = max(round(perimeter / max(6.0 * pixel, 4.0 * width)), 1.0);
    let period = max(perimeter / count, 0.00001);
    let phase = abs(fract(along / period + 0.5) - 0.5);
    return sdf_coverage(vec2<f32>((phase - 0.3) * period, aa));
}

fn erf7(input: f32) -> f32 {
    let x = clamp(input, -10.0, 10.0) * 1.128379167;
    let xx = x * x;
    let y = x + (0.24295 + (0.03395 + 0.0104 * xx) * xx) * (x * xx);
    return y * inverseSqrt(1.0 + y * y);
}

// Gaussian-blurred rounded rectangle approximation also used by the wgpu backend.
fn blurred_round(p: vec2<f32>, size: vec2<f32>, radii: vec4<f32>, sigma: f32) -> f32 {
    let s = max(sigma * sqrt(2.0), 0.00001);
    let edge = min(size.x, size.y);
    let radius = clamp(corner(p, radii), 0.0, 0.5 * edge);
    let r0 = min(length(vec2<f32>(radius, 1.15 * s)), 0.5 * edge);
    let r1 = min(length(vec2<f32>(radius, 2.0 * s)), 0.5 * edge);
    let exponent = 2.0 * r1 / max(r0, 0.00001);
    let scaled = size / (2.0 * s);
    let delta = 1.25 * s * (exp(-scaled.x * scaled.x) - exp(-scaled.y * scaled.y));
    let adjusted = size + vec2<f32>(min(delta, 0.0), -max(delta, 0.0));
    let peak = (max(adjusted.x, adjusted.y) - 0.5 * radius) / (2.0 * s);
    let q = abs(p) - 0.5 * adjusted + r1;
    let major = max(max(q.x, q.y), 0.0);
    let minor = max(min(q.x, q.y), 0.0);
    var outer = major;
    if minor > 0.0 && exponent > 0.0 {
        outer = major * pow(1.0 + pow(minor / major, exponent), 1.0 / exponent);
    }
    let distance = outer + min(max(q.x, q.y), 0.0) - r1;
    return clamp(0.5 * erf7(peak) * (erf7((edge + distance) / s) - erf7(distance / s)), 0.0, 1.0);
}

fn quad_color(input: Vertex, local_footprint: mat2x2<f32>, clip: f32) -> vec4<f32> {
    let bounds = floats(input.word);
    let plain = premultiply(floats(input.word + 1u));
    let radii = floats(input.word + 3u);
    let style = floats(input.word + 6u);
    let refs = words[input.word + 7u];
    let half_size = 0.5 * bounds.zw;
    let p = input.local - bounds.xy - half_size;
    let contour = round_contour(p, half_size, radii, local_footprint);
    let coverage = sdf_coverage(contour);
    if refs.z == NO_AUX { return plain * (clip * coverage * style.x); }

    let base = globals.auxiliary_base_word + refs.z;
    let widths = floats(base);
    let border = premultiply(floats(base + 1u));
    let header = words[base + 4u];
    let stop_count = header.z & 0xffffu;
    var fill = plain;
    if stop_count > 0u { fill = gradient_fill(base, header.y, stop_count, header.z >> 16u, p, bounds.zw); }
    let inner_size = half_size - 0.5 * (widths.xz + widths.yw);
    let inner_p = p + 0.5 * (widths.yw - widths.xz);
    let inner_radii = padding_radii(2.0 * max(inner_size, vec2<f32>(0.0)), radii, widths);
    var inner = 0.0;
    if all(inner_size > vec2<f32>(0.0)) {
        inner = min(coverage, sdf_coverage(ellipse_contour(inner_p, inner_size, inner_radii, local_footprint)));
    }

    var inset = vec4<f32>(0.0);
    var outer = vec4<f32>(0.0);
    let shadows = base + 5u + 2u * stop_count;
    for (var i = 0u; i < header.w; i += 1u) {
        let settings = floats(shadows + i * 3u);
        let shape = words[shadows + i * 3u + 1u];
        let paint = premultiply(floats(shadows + i * 3u + 2u));
        if paint.a <= 0.0 { continue; }
        let spread = bitcast<vec2<f32>>(shape.xy);
        if shape.z == 0u {
            let point = p - settings.xy;
            let caster = half_size + spread;
            if any(caster <= vec2<f32>(0.0)) { continue; }
            var weight: f32;
            if settings.z > 0.0 { weight = blurred_round(point, 2.0 * caster, radii + spread.x, settings.z); }
            else { weight = sdf_coverage(round_contour(point, caster, radii + spread.x, local_footprint)); }
            outer = over(paint * weight, outer);
        } else if inner > 0.0 {
            let point = inner_p - settings.xy;
            let hole = inner_size - spread;
            var weight = 1.0;
            if all(hole > vec2<f32>(0.0)) {
                let rx = max(inner_radii.x - spread.x, vec4<f32>(0.0));
                let ry = max(inner_radii.y - spread.y, vec4<f32>(0.0));
                if settings.z > 0.0 { weight -= blurred_round(point, 2.0 * hole, min(rx, ry), settings.z); }
                else {
                    let shape_coverage = sdf_coverage(ellipse_contour(point, hole, fit_radii(2.0 * hole, rx, ry), local_footprint));
                    weight = max(inner - shape_coverage, 0.0) / inner;
                }
            }
            inset = over(paint * weight, inset);
        }
    }

    var box_weight = coverage;
    var inner_weight = inner;
    var ring = vec4<f32>(0.0);
    if style.y > 0.0 {
        let near = sdf_coverage(vec2<f32>(contour.x - style.z, contour.y));
        let far = sdf_coverage(vec2<f32>(contour.x - style.z - style.y, contour.y));
        let ring_color = premultiply(floats(base + 2u));
        ring = ring_color * (far - near);
        box_weight -= ring_color.a * (min(coverage, far) - min(coverage, near));
        inner_weight -= ring_color.a * (min(inner, far) - min(inner, near));
    }
    let band = max(box_weight - inner_weight, 0.0);
    var dash = 1.0;
    if (header.x & 1u) != 0u && band > 0.0 {
        let pixel = max(length(local_footprint[0]), length(local_footprint[1]));
        dash = dash_coverage(p, bounds.zw, radii, widths, pixel, contour.y);
    }
    let interior = over(inset, fill) * inner_weight;
    var color = interior + border * band;
    if (header.x & 2u) == 0u || (header.x & 1u) != 0u {
        color = interior + (over(border, fill) * dash + fill * (1.0 - dash)) * band;
    }
    color += outer * max(1.0 - color.a - ring.a, 0.0);
    return (ring + color * clip) * style.x;
}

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
        let weights = borders / largest;
        let total = weights.x + weights.y;
        dst = weights * min(largest / inset_scale, dst_size / total);
        src = weights * min(largest, src_size / total);
    }
    let x = t * dst_size;
    let extent = max(src_size, 0.00001);
    if x < dst.x && dst.x > 0.0 { return SliceSample(x / dst.x * src.x / extent, false, (dst_size / dst.x) * (src.x / extent)); }
    if x > dst_size - dst.y && dst.y > 0.0 {
        let texel = src_size - (dst_size - x) / dst.y * src.y;
        return SliceSample(texel / extent, false, (dst_size / dst.y) * (src.y / extent));
    }
    let center = max(dst_size - dst.x - dst.y, 0.00001);
    let src_center = src_size - src.x - src.y;
    if mode == 0u || src_center <= 0.00001 {
        let texel = src.x + (x - dst.x) / center * src_center;
        return SliceSample(texel / extent, true, (dst_size / center) * (max(src_center, 0.0) / extent));
    }
    let natural = max(src_center / inset_scale, 0.00001);
    var rate = 1.0 / natural;
    if mode == 2u { rate = max(floor(center / natural + 0.5), 1.0) / center; }
    let inset = min(0.5, src_center * 0.5);
    let texel = clamp(fract((x - dst.x) * rate) * src_center, inset, src_center - inset);
    return SliceSample((src.x + texel) / extent, true, rate * (src_center / extent) * dst_size);
}

fn sprite_coord(coord: f32, lo: f32, hi: f32, dimension: f32) -> f32 {
    if lo >= 0.0 && hi <= 1.0 && hi - lo < 1.0 {
        let inset = min(0.5 / dimension, 0.5 * (hi - lo));
        return clamp(coord, lo + inset, hi - inset);
    }
    return coord;
}

fn sprite_sample(input: Vertex, footprint: mat2x2<f32>, kind: u32) -> vec4<f32> {
    let bounds = floats(input.word);
    let uv = floats(input.word + 2u);
    let params = floats(input.word + 6u);
    let refs = words[input.word + 7u];
    let image_extent = vec2<f32>(textureDimensions(image));
    let size = abs(uv.zw - uv.xy) * image_extent;
    var fitted = bounds.zw;
    if params.x != 0.0 && all(size > vec2<f32>(0.0)) {
        let ratio = bounds.zw / size;
        fitted = size * select(max(ratio.x, ratio.y), min(ratio.x, ratio.y), params.x == 1.0);
    }
    if any(fitted <= vec2<f32>(0.0)) { return vec4<f32>(0.0); }
    let center = input.local - bounds.xy - bounds.zw * 0.5;
    var unit = 0.5 + center / fitted;
    if params.x == 1.0 && any(abs(unit - 0.5) >= vec2<f32>(0.5)) { return vec4<f32>(0.0); }
    if params.z <= 0.0 { return vec4<f32>(0.0); }
    if params.z < 1.0 && any(unit != vec2<f32>(0.5)) {
        let direction = select(1.0, -1.0, (refs.w & 32u) != 0u);
        let turn = fract(direction * (atan2(unit.x - 0.5, 0.5 - unit.y) - params.w) / TAU);
        if turn > params.z { return vec4<f32>(0.0); }
    }
    var gradient = (uv.zw - uv.xy) / fitted;
    if refs.z != NO_AUX {
        let widths = floats(globals.auxiliary_base_word + refs.z);
        let x = slice_axis(unit.x, fitted.x, size.x, widths.xy, params.y, refs.w & 3u);
        let y = slice_axis(unit.y, fitted.y, size.y, widths.zw, params.y, (refs.w >> 2u) & 3u);
        if (refs.w & 16u) != 0u && x.center && y.center { return vec4<f32>(0.0); }
        gradient *= vec2<f32>(x.slope, y.slope);
        unit = vec2<f32>(x.unit, y.unit);
    }
    var coord = mix(uv.xy, uv.zw, unit);
    if kind == SPRITE {
        let lo = min(uv.xy, uv.zw);
        let hi = max(uv.xy, uv.zw);
        coord = vec2<f32>(sprite_coord(coord.x, lo.x, hi.x, image_extent.x), sprite_coord(coord.y, lo.y, hi.y, image_extent.y));
    }
    var color = textureSampleGrad(image, image_sampler, coord, gradient * footprint[0], gradient * footprint[1]);
    if globals.texture_alpha_mode == 1u { color = premultiply(color); }
    else if globals.texture_alpha_mode == 2u { color.a = 1.0; }
    return color * premultiply(floats(input.word + 1u));
}

fn apply_matrix(color: vec4<f32>, record: u32, clip: f32) -> vec4<f32> {
    let base = globals.auxiliary_base_word + record;
    let straight = vec4<f32>(select(vec3<f32>(0.0), color.rgb / max(color.a, 1e-20), color.a > 0.0), color.a);
    var mapped = vec4<f32>(dot(floats(base), straight), dot(floats(base + 1u), straight),
                          dot(floats(base + 2u), straight), dot(floats(base + 3u), straight)) + floats(base + 4u);
    let alpha = clamp(mapped.a, 0.0, 1.0);
    mapped.a = min(mix(min(max(color.a, 0.0), alpha), alpha, clip), clip);
    return premultiply(mapped);
}

fn filtered_backdrop(pixel: vec2<i32>, params: vec4<f32>) -> vec4<f32> {
    let sigma = params.x;
    let radius = i32(ceil(3.0 * sigma));
    let axis = select(vec2<i32>(0, 1), vec2<i32>(1, 0), params.y > 0.0);
    let limit = vec2<i32>(textureDimensions(image)) - 1;
    var color = vec4<f32>(0.0);
    var weights = 0.0;
    for (var i = -radius; i <= radius; i += 1) {
        let t = f32(i) / sigma;
        let value = textureLoad(image, clamp(pixel + i * axis, vec2<i32>(0), limit), 0);
        let luma = max(0.0, dot(value.rgb, vec3<f32>(0.2126, 0.7152, 0.0722)) / max(value.a, 0.000001));
        let weight = exp(-0.5 * t * t) * mix(1.0, 1.0 / (1.0 + luma), smoothstep(1.0, 2.0, luma));
        color += value * weight;
        weights += weight;
    }
    return color / weights;
}

@fragment
fn packet_fs(input: Vertex) -> @location(0) vec4<f32> {
    let footprint = mat2x2<f32>(dpdx(input.local), dpdy(input.local));
    let world_footprint = mat2x2<f32>(dpdx(input.world), dpdy(input.world));
    let refs = words[input.word + 7u];
    let clip = clip_coverage(input.world, world_footprint, refs.y);
    let kind = refs.x;
    if kind == QUAD { return quad_color(input, footprint, clip); }
    if kind == BLUR { return filtered_backdrop(vec2<i32>(input.position.xy), floats(input.word + 6u)); }
    let bounds = floats(input.word);
    let radii = floats(input.word + 3u);
    let p = input.local - bounds.xy - bounds.zw * 0.5;
    let rounded = sdf_coverage(round_contour(p, bounds.zw * 0.5, radii, footprint));
    if kind == BACKDROP {
        let params = floats(input.word + 6u);
        let limit = vec2<i32>(textureDimensions(image)) - 1;
        let pixel = clamp(vec2<i32>(input.position.xy - params.xy), vec2<i32>(0), limit);
        let original = textureLoad(secondary_image, pixel, 0);
        let filtered = textureLoad(image, pixel, 0);
        let luma = dot(filtered.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
        let saturated = vec4<f32>(mix(vec3<f32>(luma), filtered.rgb, params.z), filtered.a);
        return mix(original, saturated, clip * rounded * params.w);
    }
    if kind == SPRITE || kind == EXTERNAL_TEXTURE {
        return sprite_sample(input, footprint, kind) * (clip * rounded);
    }

    let color = floats(input.word + 1u);
    let uv = floats(input.word + 2u);
    let unit = (input.local - bounds.xy) / bounds.zw;
    if kind == LAYER {
        let limit = vec2<i32>(textureDimensions(image)) - 1;
        let pixel = clamp(vec2<i32>(unit * vec2<f32>(limit + 1)), vec2<i32>(0), limit);
        let texel = textureLoad(image, pixel, 0);
        if refs.z == NO_AUX { return texel * color.a; }
        return apply_matrix(texel, refs.z, clip) * color.a;
    }
    let texel = textureSampleLevel(image, image_sampler, mix(uv.xy, uv.zw, unit), 0.0);
    if kind == MASK { return premultiply(color) * (texel.r * clip); }
    if kind == COLOR_GLYPH { return texel * (color.a * clip); }
    if kind == COLOR_GLYPH_TINT { return premultiply(color) * (texel.a * clip); }
    return vec4<f32>(0.0);
}
