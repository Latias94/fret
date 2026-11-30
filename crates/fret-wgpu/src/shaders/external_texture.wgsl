@group(2) @binding(0) var image: texture_2d<f32>;
@group(2) @binding(1) var image_sampler: sampler;
@group(2) @binding(2) var filtered_image: texture_2d<f32>;

struct FilterParams {
    offset: vec2<f32>,
    step: vec2<f32>,
    decode_srgb: u32,
    white: f32,
    sigma: f32,
    _padding: f32,
}
@group(2) @binding(3) var<uniform> blur_params: FilterParams;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> QuadVertex {
    return quad_vertex(vertex, instance, 0.0);
}

@vertex
fn vs_filter(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
    let unit = vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u));
    return vec4<f32>(2.0 * unit.x - 1.0, 1.0 - 2.0 * unit.y, 0.0, 1.0);
}

fn load_linear(pixel: vec2<i32>) -> vec4<f32> {
    let last = vec2<i32>(textureDimensions(image)) - 1;
    let texel = textureLoad(image, clamp(pixel, vec2<i32>(0), last), 0);
    if blur_params.decode_srgb != 0u && texel.a > 0.0 {
        return vec4<f32>(srgb_to_linear(texel.rgb / texel.a) * texel.a, texel.a);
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

@fragment
fn fs_backdrop(input: QuadVertex) -> @location(0) vec4<f32> {
    let item = instances[input.instance];
    let coverage = clip_coverage(input, item) * item.params[0].a;
    if coverage == 0.0 { discard; }
    let pixel = input.position.xy - blur_params.offset;
    let sharp = load_linear(vec2<i32>(pixel));
    let uv = pixel / (blur_params.step.x * vec2<f32>(textureDimensions(filtered_image)));
    let blurred = textureSampleLevel(filtered_image, image_sampler, uv, 0.0);
    let composite = mix(sharp, blurred, coverage);
    if globals.target_encoding == 2u {
        return target_color(vec4<f32>(composite.rgb / globals.hdr_white_scale, composite.a));
    }
    return composite;
}

fn external_sample(input: QuadVertex) -> vec4<f32> {
    let rect = instances[input.instance].params[1];
    let uv = mix(rect.xy, rect.zw, input.unit);
    return textureSampleGrad(image, image_sampler, uv, dpdx(uv), dpdy(uv));
}

@fragment
fn fs_main(input: QuadVertex) -> @location(0) vec4<f32> {
    let item = instances[input.instance];
    let texel = external_sample(input);
    let coverage = clip_coverage(input, item);
    if coverage == 0.0 { discard; }
    return sampled_color(texel, item.params[0], u32(item.params[2].x)) * coverage;
}

fn layer_mask(input: QuadVertex) -> vec4<f32> {
    // Layer textures store premultiplied linear color at SDR white = 1.
    let item = instances[input.instance];
    let source = external_sample(input) * (clip_coverage(input, item) * item.params[0].a);
    return vec4<f32>(clamp(source.rgb, vec3<f32>(0.0), vec3<f32>(source.a)), source.a);
}

@fragment
fn fs_screen_mask(input: QuadVertex) -> @location(0) vec4<f32> {
    return layer_mask(input);
}

@fragment
fn fs_multiply_mask(input: QuadVertex) -> @location(0) vec4<f32> {
    let source = layer_mask(input);
    return vec4<f32>(vec3<f32>(source.a) - source.rgb, source.a);
}
