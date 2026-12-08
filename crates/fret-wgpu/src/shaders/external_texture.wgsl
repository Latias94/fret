@group(1) @binding(0) var image: texture_2d<f32>;
@group(1) @binding(1) var image_sampler: sampler;
@group(1) @binding(2) var filtered_image: texture_2d<f32>;

struct FilterParams {
    offset: vec2<f32>,
    step: vec2<f32>,
    decode_srgb: u32,
    white: f32,
    sigma: f32,
    saturation: f32,
    extent: vec2<u32>,
}
@group(1) @binding(3) var<uniform> blur_params: FilterParams;
@group(1) @binding(4) var scene_underlay: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> FretVertex {
    return fret_primitive_vertex(vertex, instance * 4u);
}

@vertex
fn vs_filter(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
    let unit = vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u));
    return vec4<f32>(2.0 * unit.x - 1.0, 1.0 - 2.0 * unit.y, 0.0, 1.0);
}

fn load_linear(pixel: vec2<i32>) -> vec4<f32> {
    let last = vec2<i32>(blur_params.extent) - 1;
    let texel = textureLoad(image, clamp(pixel, vec2<i32>(0), last), 0);
    if blur_params.decode_srgb != 0u && texel.a > 0.0 {
        return vec4<f32>(fret_srgb_to_linear(texel.rgb / texel.a) * texel.a, texel.a);
    }
    return texel;
}

@fragment
fn fs_scene_copy(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let texel = load_linear(vec2<i32>(position.xy + blur_params.offset));
    return vec4<f32>(texel.rgb / blur_params.white, texel.a);
}

@fragment
fn fs_reduce(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(position.xy) * 2;
    return 0.25 * (load_linear(pixel) + load_linear(pixel + vec2<i32>(1, 0))
        + load_linear(pixel + vec2<i32>(0, 1)) + load_linear(pixel + vec2<i32>(1, 1)));
}

@fragment
fn fs_gaussian(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(position.xy);
    let axis = vec2<i32>(blur_params.step);
    let radius = i32(ceil(3.0 * blur_params.sigma));
    var sum = vec4<f32>(0.0);
    var weights = 0.0;
    for (var i = -radius; i <= radius; i += 1) {
        let x = f32(i) / blur_params.sigma;
        let weight = exp(-0.5 * x * x);
        sum += weight * load_linear(pixel + i * axis);
        weights += weight;
    }
    return sum / weights;
}

fn backdrop_coverage(input: FretVertex) -> f32 {
    let word = input.instance;
    let refs = fret_instances[word + 3u];
    return fret_clip_coverage(input, refs.x) * fret_float_word(word + 1u).a;
}

@fragment
fn fs_backdrop_coverage(input: FretVertex) -> @location(0) vec4<f32> {
    let coverage = backdrop_coverage(input);
    if coverage == 0.0 { discard; }
    return vec4<f32>(0.0, 0.0, 0.0, coverage);
}

fn filtered_backdrop(pixel: vec2<f32>) -> vec4<f32> {
    let stride = blur_params.step.x;
    let sample_pixel = clamp(pixel / stride, vec2<f32>(0.5), ceil(vec2<f32>(blur_params.extent) / stride) - 0.5);
    let uv = sample_pixel / vec2<f32>(textureDimensions(filtered_image));
    let color = textureSampleLevel(filtered_image, image_sampler, uv, 0.0);
    if blur_params.saturation == 1.0 { return color; }
    let luma = dot(color.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    return vec4<f32>(mix(vec3<f32>(luma), color.rgb, blur_params.saturation), color.a);
}

fn backdrop_target_color(color: vec4<f32>) -> vec4<f32> {
    if (fret_globals.flags & FRET_SOFTWARE_SRGB) != 0u {
        return fret_target_color(vec4<f32>(color.rgb / fret_globals.hdr_white_scale, color.a));
    }
    return color;
}

@fragment
fn fs_backdrop(input: FretVertex) -> @location(0) vec4<f32> {
    let coverage = backdrop_coverage(input);
    if coverage == 0.0 { discard; }
    let pixel = input.position.xy - blur_params.offset;
    return backdrop_target_color(mix(load_linear(vec2<i32>(pixel)), filtered_backdrop(pixel), coverage));
}

@fragment
fn fs_backdrop_source(input: FretVertex) -> @location(0) vec4<f32> {
    let coverage = backdrop_coverage(input);
    if coverage == 0.0 { discard; }
    return backdrop_target_color(filtered_backdrop(input.position.xy - blur_params.offset)) * coverage;
}

const FRET_LAYER_IMAGE: u32 = 4u;
override FRET_COLOR_MATRIX: bool = false;

fn apply_color_matrix(color: vec4<f32>, handle: u32, clip: f32) -> vec4<f32> {
    let base = fret_aux_record(handle);
    var straight = vec4<f32>(0.0);
    if color.a > 0.0 {
        straight = vec4<f32>(color.rgb / color.a, color.a);
    }
    let mapped = vec4<f32>(dot(fret_float_word(base), straight),
                           dot(fret_float_word(base + 1u), straight),
                           dot(fret_float_word(base + 2u), straight),
                           dot(fret_float_word(base + 3u), straight))
                 + fret_float_word(base + 4u);
    let alpha = clamp(mapped.a, 0.0, 1.0);
    let clipped_alpha = min(mix(min(max(color.a, 0.0), alpha), alpha, clip), clip);
    return fret_premultiply(vec4<f32>(mapped.rgb, clipped_alpha));
}

fn external_sample(input: FretVertex, flags: u32) -> vec4<f32> {
    let rect = fret_float_word(input.instance + 2u);
    var uv = mix(rect.xy, rect.zw, input.unit);
    let dx = dpdx(uv);
    let dy = dpdy(uv);
    if (flags & FRET_LAYER_IMAGE) != 0u {
        let size = vec2<f32>(textureDimensions(image));
        let half_texel = 0.5 / size;
        uv = clamp(uv, rect.xy + half_texel, rect.zw - half_texel);
        if (fret_globals.flags & FRET_WORLD_RASTER_FILTER) != 0u {
            return fret_sample_raster_tile(image, image_sampler, uv * size, rect.xy * size, rect.zw * size,
                                           dx * size, dy * size);
        }
        // Cropped isolated layers map back to the same physical pixel grid.
        // Read the corresponding texel directly when the projection preserves it.
        let pixel = uv * size;
        let epsilon = vec2<f32>(0.0001);
        if all(abs(dx * size - vec2<f32>(1.0, 0.0)) < epsilon) &&
           all(abs(dy * size - vec2<f32>(0.0, 1.0)) < epsilon) &&
           all(abs(fract(pixel) - 0.5) < epsilon) {
            return textureLoad(image, vec2<i32>(pixel), 0);
        }
    }
    return textureSampleGrad(image, image_sampler, uv, dx, dy);
}

fn external_color(input: FretVertex) -> vec4<f32> {
    let word = input.instance;
    let refs = fret_instances[word + 3u];
    let texel = layer_sample(input, refs);
    let coverage = fret_clip_coverage(input, refs.x);
    if coverage == 0.0 { discard; }
    return fret_sampled_color(texel, fret_float_word(word + 1u), refs.y) * coverage;
}

fn layer_sample(input: FretVertex, refs: vec4<u32>) -> vec4<f32> {
    let texel = external_sample(input, refs.y);
    if FRET_COLOR_MATRIX {
        return apply_color_matrix(texel, refs.z, fret_clip_coverage(input, refs.w));
    }
    return texel;
}

@fragment
fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
    return fret_dither_sdr(external_color(input), input.position.xy);
}

@fragment
fn fs_darken(input: FretVertex) -> @location(0) vec4<f32> {
    let color = external_color(input);
    if color.a == 0.0 { discard; }
    return fret_dither_sdr(color, input.position.xy);
}

@fragment
fn fs_dst_in(input: FretVertex) -> @location(0) vec4<f32> {
    let word = input.instance;
    let refs = fret_instances[word + 3u];
    let alpha = layer_sample(input, refs).a * fret_float_word(word + 1u).a;
    let clip = fret_clip_coverage(input, refs.x);
    if clip == 0.0 { discard; }
    return vec4<f32>(0.0, 0.0, 0.0, min(1.0, 1.0 - clip + alpha));
}

@fragment
fn fs_scene_dst_in_underlay(input: FretVertex) -> @location(0) vec4<f32> {
    let word = input.instance;
    let refs = fret_instances[word + 3u];
    let alpha = layer_sample(input, refs).a * fret_float_word(word + 1u).a;
    let clip = fret_clip_coverage(input, refs.x);
    if clip == 0.0 { discard; }
    let keep = min(1.0, 1.0 - clip + alpha);
    let restore = 1.0 - keep;
    if restore == 0.0 { discard; }
    let max_pixel = max(vec2<i32>(textureDimensions(scene_underlay)) - 1, vec2<i32>(0));
    let pixel = clamp(vec2<i32>(input.position.xy), vec2<i32>(0), max_pixel);
    return textureLoad(scene_underlay, pixel, 0) * restore;
}

fn layer_mask(input: FretVertex) -> vec4<f32> {
    // Layer textures store premultiplied linear color at SDR white = 1.
    let word = input.instance;
    let refs = fret_instances[word + 3u];
    let source = layer_sample(input, refs) * (fret_clip_coverage(input, refs.x) * fret_float_word(word + 1u).a);
    return vec4<f32>(clamp(source.rgb, vec3<f32>(0.0), vec3<f32>(source.a)), source.a);
}

@fragment
fn fs_scene_mask(input: FretVertex) -> @location(0) vec4<f32> {
    let paint = scene_layer_paint(input);
    return vec4<f32>(0.0, 0.0, 0.0, paint.coverage);
}

@fragment
fn fs_scene_source(input: FretVertex) -> @location(0) vec4<f32> {
    return scene_layer_paint(input).color;
}

struct SceneLayerPaint {
    color: vec4<f32>,
    coverage: f32,
}

fn scene_keep(underlay: vec4<f32>, final_color: vec4<f32>, coverage: f32) -> f32 {
    // A destination-dependent draw can attenuate RGB without reducing alpha.
    let ratio = select(vec4<f32>(1.0), final_color / max(underlay, vec4<f32>(1e-20)),
                       underlay > vec4<f32>(0.0));
    return clamp(min(1.0 - coverage, min(min(ratio.x, ratio.y), min(ratio.z, ratio.w))), 0.0, 1.0);
}

fn scene_layer_paint(input: FretVertex) -> SceneLayerPaint {
    let word = input.instance;
    let refs = fret_instances[word + 3u];
    let clip = fret_clip_coverage(input, select(refs.x, refs.w, FRET_COLOR_MATRIX));
    if !FRET_COLOR_MATRIX && clip == 0.0 { discard; }
    let rect = fret_float_word(word + 2u);
    let size = vec2<f32>(textureDimensions(image));
    let last_pixel = max(vec2<i32>(round(rect.zw * size)) - 1, vec2<i32>(0));
    let pixel = clamp(vec2<i32>(mix(rect.xy, rect.zw, input.unit) * size), vec2<i32>(0), last_pixel);
    let coverage = clamp(textureLoad(filtered_image, pixel, 0).a, 0.0, 1.0);
    let linear_underlay = textureLoad(scene_underlay, pixel, 0);
    let linear_final = textureLoad(image, pixel, 0);
    let opacity = fret_float_word(word + 1u).a;
    if FRET_COLOR_MATRIX {
        let keep = scene_keep(linear_underlay, linear_final, coverage);
        let isolated = linear_final - linear_underlay * keep;
        let mapped = apply_color_matrix(isolated, refs.z, clip);
        if coverage == 0.0 && all(linear_final == linear_underlay) && all(mapped == vec4<f32>(0.0)) {
            discard;
        }
        let max_keep = select(1.0, (1.0 - mapped.a) / linear_underlay.a, linear_underlay.a > 0.0);
        let filtered_keep = clamp(keep + isolated.a - mapped.a, 0.0, min(1.0, max_keep));
        let linear_result = linear_underlay * filtered_keep + mapped;
        let underlay = fret_target_color(linear_underlay);
        let final_color = fret_target_color(linear_result);
        let target_keep = scene_keep(underlay, final_color, 1.0 - filtered_keep);
        return SceneLayerPaint((final_color - underlay * target_keep) * opacity,
                               (1.0 - target_keep) * opacity);
    }
    let underlay = fret_target_color(linear_underlay);
    let final_color = fret_target_color(linear_final);
    if coverage == 0.0 && all(final_color == underlay) { discard; }
    let keep = scene_keep(underlay, final_color, coverage);
    let weight = clip * opacity;
    return SceneLayerPaint((final_color - underlay * keep) * weight, (1.0 - keep) * weight);
}

@fragment
fn fs_screen_mask(input: FretVertex) -> @location(0) vec4<f32> {
    return layer_mask(input);
}

@fragment
fn fs_multiply_mask(input: FretVertex) -> @location(0) vec4<f32> {
    let source = layer_mask(input);
    return vec4<f32>(vec3<f32>(source.a) - source.rgb, source.a);
}
