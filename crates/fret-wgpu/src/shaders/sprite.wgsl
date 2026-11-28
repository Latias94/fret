@group(2) @binding(0) var atlas: texture_2d<f32>;
@group(2) @binding(1) var atlas_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> QuadVertex {
    return quad_vertex(vertex, instance, 0.0);
}

fn slice_axis(t: f32, dst_size: f32, src_size: f32, borders: vec2<f32>) -> f32 {
    let total = borders.x + borders.y;
    let dst = borders * min(1.0, dst_size / max(total, 0.00001));
    let src = borders * min(1.0, src_size / max(total, 0.00001));
    let x = t * dst_size;
    if x < dst.x { return x / dst.x * src.x; }
    if x > dst_size - dst.y {
        return src_size - (dst_size - x) / max(dst.y, 0.00001) * src.y;
    }
    let center = max(dst_size - dst.x - dst.y, 0.00001);
    return src.x + (x - dst.x) / center * (src_size - src.x - src.y);
}

@fragment
fn fs_main(input: QuadVertex) -> @location(0) vec4<f32> {
    let item = instances[input.instance];
    let uv = item.params[1];
    let insets = max(item.params[2], vec4<f32>(0.0));
    let atlas_size = vec2<f32>(textureDimensions(atlas));
    let image_size = abs(uv.zw - uv.xy) * atlas_size;
    var t = input.unit;
    if any(insets > vec4<f32>(0.0)) {
        let size = item.bounds.zw;
        t = vec2<f32>(slice_axis(t.x, size.x, image_size.x, insets.xy),
                      slice_axis(t.y, size.y, image_size.y, insets.zw)) / max(image_size, vec2<f32>(0.00001));
    }
    let inset = min(0.5 / atlas_size, 0.5 * abs(uv.zw - uv.xy));
    let coord = clamp(mix(uv.xy, uv.zw, t), min(uv.xy, uv.zw) + inset, max(uv.xy, uv.zw) - inset);
    let texel = textureSample(atlas, atlas_sampler, coord);
    if outside_clip(input, item.clip_rect) { discard; }
    return sampled_color(texel, item.params[0], u32(item.params[3].x));
}
