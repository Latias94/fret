@vertex fn vs_main(@builtin(vertex_index) vertex: u32,
                   @builtin(instance_index) instance: u32) -> FretVertex {
    return fret_quad_vertex(vertex, instance, 0.0);
}

fn pixel_point(point: vec2<f32>, size: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(point.x, 1.0 - point.y) * size;
}

fn distance_to_segment(point: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let segment = b - a;
    let t = clamp(dot(point - a, segment) / max(dot(segment, segment), 0.0001), 0.0, 1.0);
    return distance(point, a + t * segment);
}

@fragment fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
    let item = fret_instances[input.instance];
    let clip = fret_clip_coverage(input, item.clip);
    if clip == 0.0 { discard; }
    let size = item.bounds.zw;
    let point = input.unit * size;
    let a = pixel_point(fret_material_payload_vec4(item, 0u).xy, size);
    let b = pixel_point(fret_material_payload_vec4(item, 0u).zw, size);
    let c = pixel_point(fret_material_payload_vec4(item, 1u).xy, size);

    var previous = a;
    var curve_distance = distance(point, a);
    for (var i = 1u; i <= 24u; i += 1u) {
        let t = f32(i) / 24.0;
        let next = mix(mix(a, b, t), mix(b, c, t), t);
        curve_distance = min(curve_distance, distance_to_segment(point, previous, next));
        previous = next;
    }
    var coverage = 1.0 - smoothstep(1.0, 2.0, curve_distance);
    var color = vec3<f32>(0.18, 0.63, 1.0);

    let handles = array(a, b, c);
    let selected = u32(fret_material_payload_vec4(item, 1u).z);
    for (var i = 0u; i < 3u; i += 1u) {
        let handle = 1.0 - smoothstep(4.0, 5.0, distance(point, handles[i]));
        if handle > 0.0 {
            color = mix(color, select(vec3<f32>(0.8), vec3<f32>(1.0, 0.5, 0.15), i == selected), handle);
            coverage = max(coverage, handle);
        }
    }
    return fret_target_color(fret_premultiply(vec4<f32>(color, coverage * fret_material_opacity(item) * clip)));
}
