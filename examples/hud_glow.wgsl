// Fret supplies QUAD_SHADER_PRELUDE and the draw instance for this material.
const HOT_GLOW: vec3<f32> = vec3<f32>(0.08, 0.90, 0.62);
const TAU: f32 = 6.2831853;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> FretVertex {
    return fret_quad_vertex(vertex, instance, 0.0);
}

@fragment
fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
    let item = fret_instances[input.instance];
    // The live HUD opts in to an RGB override in the instance payload.
    let glow_rgb = select(HOT_GLOW, fret_material_payload_vec4(item, 0u).yzw, fret_material_payload_vec4(item, 1u).x > 0.5);
    let point = input.unit * 2.0 - 1.0;
    let radius = length(point);
    let aa = max(fwidth(radius), 0.002);
    let clip = fret_clip_coverage(input, item.clip);
    if clip == 0.0 { discard; }

    let ready = clamp(fret_material_payload_vec4(item, 0u).x, 0.0, 1.0);
    let angle = fract(atan2(point.x, -point.y + 0.00001) / TAU + 1.0);
    let charged = 1.0 - smoothstep(ready - 0.008, ready, angle);
    let distance = abs(radius - 0.67);
    let ring = 1.0 - smoothstep(0.065 - aa, 0.065 + aa, distance);
    let bloom = exp(-11.0 * distance) * charged * 0.50;
    let dial = 1.0 - smoothstep(0.56, 0.56 + aa, radius);
    let wave = cos(angle * TAU * 12.0);
    var tick = 0.0;
    if wave > 0.0 {
        tick = pow(wave, 20.0) * (1.0 - smoothstep(0.02, 0.04, abs(radius - 0.82)));
    }

    let color = mix(vec3<f32>(0.13, 0.22, 0.30), glow_rgb, charged);
    let base = fret_premultiply(vec4<f32>(vec3<f32>(0.02, 0.07, 0.10), dial * 0.95));
    let glow = fret_premultiply(vec4<f32>(glow_rgb, bloom));
    let face = fret_premultiply(vec4<f32>(color, max(ring, tick * 0.40)));
    return fret_target_color((face + (glow + base * (1.0 - glow.a)) * (1.0 - face.a)) * (fret_material_opacity(item) * clip));
}
