struct Scene {
    orbit: vec2<f32>,
    aspect: f32,
    _pad: f32,
}
@group(0) @binding(0) var<uniform> scene: Scene;

struct ArenaVertex {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) pigment: vec4<f32>,
}

struct Raster {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec3<f32>,
}

@vertex fn vs_main(vertex: ArenaVertex) -> Raster {
    let c = scene.orbit.x;
    let s = scene.orbit.y;
    let p = vertex.position;
    let x = c * p.x + s * p.z;
    let z = c * p.z - s * p.x;
    let y = p.y - 1.12;
    let depth = 8.2 - (0.966 * z + 0.259 * y);
    let up = 0.966 * y - 0.259 * z;
    let diffuse = max(0.0, dot(vertex.normal, normalize(vec3(-0.48, 0.8, 0.4))));
    let lit = vertex.pigment.rgb * mix(0.32 + 0.68 * diffuse, 1.0, vertex.pigment.a);
    let fog = smoothstep(9.0, 19.0, depth);
    var out: Raster;
    // Infinite-far reverse-Z projection. The caller clears depth to zero.
    out.position = vec4(2.45 * x / scene.aspect, 2.45 * up, 0.46, depth);
    out.color = mix(lit, vec3(0.025, 0.010, 0.033), fog);
    return out;
}

@fragment fn fs_main(in: Raster) -> @location(0) vec4<f32> {
    return vec4(in.color, 1.0);
}
