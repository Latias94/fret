@group(1) @binding(0) var<storage, read> mesh_words: array<u32>;

struct StrokeOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) point: vec2<f32>,
    @location(2) surface_position: vec4<f32>,
    @location(3) @interpolate(flat) instance: u32,
    @location(4) color: vec4<f32>,
}

fn mesh_float(word: u32) -> f32 {
    return bitcast<f32>(mesh_words[word]);
}

@vertex fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> StrokeOutput {
    let first_index = fret_instances[instance].payload[0u].x;
    let offset = 6u * mesh_words[first_index + vertex];
    let point = vec2<f32>(mesh_float(offset), mesh_float(offset + 1u));
    let color = vec4<f32>(mesh_float(offset + 2u), mesh_float(offset + 3u),
                          mesh_float(offset + 4u), mesh_float(offset + 5u));
    let frame = fret_vertex(point, vec2<f32>(0.0), instance);
    return StrokeOutput(frame.position, frame.point, frame.surface_position, instance, color);
}

@fragment fn fs_main(input: StrokeOutput) -> @location(0) vec4<f32> {
    let frame = FretVertex(input.position, input.point, vec2<f32>(0.0), input.surface_position, input.instance);
    let item = fret_instances[input.instance];
    let coverage = fret_clip_coverage(frame, item.clip);
    return fret_target_color(input.color * (coverage * fret_material_opacity(item)));
}
