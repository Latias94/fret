@vertex fn vs_main(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> FretVertex {
    return fret_quad_vertex(v, i, 0.0);
}

fn hue_srgb(hue: f32) -> vec3f {
    let sector = fract(hue + vec3f(0.0, 2.0 / 3.0, 1.0 / 3.0)) * 6.0;
    return clamp(abs(sector - 3.0) - 1.0, vec3f(0.0), vec3f(1.0));
}

@fragment fn fs_main(input: FretVertex) -> @location(0) vec4f {
    let item = fret_instances[input.instance];
    let coverage = fret_clip_coverage(input, item.clip) * fret_material_opacity(item);
    let params = fret_material_payload_vec4(item, 0u);
    let uv = clamp(input.unit, vec2f(0.0), vec2f(1.0));
    var srgb = (1.0 - uv.y) * mix(vec3f(1.0), hue_srgb(params.x / 360.0), uv.x);
    if params.y == 1.0 {
        srgb = hue_srgb(uv.x);
    }
    // Round half-bytes up as in the hex model, allowing a small raster interpolation error.
    let linear = fret_srgb_to_linear(floor(srgb * 255.0 + 0.501) / 255.0);
    return fret_target_color(vec4f(linear * coverage, coverage));
}
