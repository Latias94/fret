@group(2) @binding(0) var image: texture_2d<f32>;
@group(2) @binding(1) var image_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> QuadVertex {
    return quad_vertex(vertex, instance, 0.0);
}

fn blur_at(pixel: vec2<f32>, radius: f32) -> vec4<f32> {
    let size = vec2<f32>(textureDimensions(image));
    let center = pixel / size;
    let step = radius / size;
    // A separable five-tap kernel in each direction, paired through bilinear filtering.
    let offset = array<f32, 3>(-1.333333, 0.0, 1.333333);
    let weight = array<f32, 3>(0.3125, 0.375, 0.3125);
    var color = vec4<f32>(0.0);
    for (var y = 0u; y < 3u; y += 1u) {
        for (var x = 0u; x < 3u; x += 1u) {
            let uv = center + vec2<f32>(offset[x], offset[y]) * step;
            color += textureSampleLevel(image, image_sampler, uv, 0.0) * weight[x] * weight[y];
        }
    }
    return color;
}

fn external_color(input: QuadVertex) -> vec4<f32> {
    let item = instances[input.instance];
    let uv = item.params[1];
    let sample_uv = mix(uv.xy, uv.zw, input.unit);
    let dx = dpdx(sample_uv);
    let dy = dpdy(sample_uv);
    let coverage = clip_coverage(input, item);
    if coverage == 0.0 { discard; }
    if item.params[2].y > 0.0 {
        return blur_at(input.position.xy, item.params[2].y * globals.scale_factor) * coverage;
    }
    let texel = textureSampleGrad(image, image_sampler, sample_uv, dx, dy);
    return sampled_color(texel, item.params[0], u32(item.params[2].x)) * coverage;
}

@fragment
fn fs_main(input: QuadVertex) -> @location(0) vec4<f32> {
    return external_color(input);
}

@fragment
fn fs_multiply_mask(input: QuadVertex) -> @location(0) vec4<f32> {
    let source = external_color(input);
    return vec4<f32>(vec3<f32>(source.a) - source.rgb, source.a);
}
