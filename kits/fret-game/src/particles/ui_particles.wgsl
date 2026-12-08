@group(1) @binding(0) var<storage, read> particle_words: array<u32>;
@group(2) @binding(0) var particle_atlas: texture_2d<f32>;
@group(2) @binding(1) var particle_sampler: sampler;

const PARTICLE_CORNERS = array<vec2<f32>, 6>(
    vec2<f32>(0.0, 0.0), vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0),
    vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 1.0),
);

struct ParticleVertex {
    @builtin(position) position: vec4<f32>,
    @location(0) point: vec2<f32>,
    @location(1) unit: vec2<f32>,
    @location(2) surface_position: vec4<f32>,
    @location(3) @interpolate(flat) instance: u32,
    @location(4) @interpolate(flat) color: vec4<f32>,
    @location(5) @interpolate(flat) style: vec2<f32>,
    @location(6) atlas_uv: vec2<f32>,
    @location(7) @interpolate(flat) atlas_rect: vec4<f32>,
}

fn particle_vec4(offset: u32) -> vec4<f32> {
    return bitcast<vec4<f32>>(vec4<u32>(particle_words[offset], particle_words[offset + 1u],
                                       particle_words[offset + 2u], particle_words[offset + 3u]));
}

@vertex fn vs_main(@builtin(vertex_index) vertex: u32,
                   @builtin(instance_index) instance: u32) -> ParticleVertex {
    let payload = fret_instances[instance].payload[0u];
    let index = vertex / 6u;
    let storage_count = arrayLength(&particle_words) / 16u;
    if index >= payload.y || payload.x >= storage_count || index >= storage_count - payload.x {
        // All six vertices coincide outside the clip volume for an absent record.
        return ParticleVertex(vec4<f32>(2.0, 2.0, 2.0, 1.0), vec2<f32>(0.0), vec2<f32>(0.0),
                              vec4<f32>(0.0), instance, vec4<f32>(0.0), vec2<f32>(0.0),
                              vec2<f32>(0.0), vec4<f32>(0.0));
    }
    let offset = (payload.x + index) * 16u;
    let pos_size = particle_vec4(offset);
    let rot_shape = particle_vec4(offset + 4u);
    let color = particle_vec4(offset + 8u);
    let atlas = particle_vec4(offset + 12u);
    let uv = PARTICLE_CORNERS[vertex % 6u];
    let local = (uv - vec2<f32>(0.5)) * pos_size.zw;
    let rotated = mat2x2<f32>(rot_shape.xy, vec2<f32>(-rot_shape.y, rot_shape.x)) * local;
    let world_pos = pos_size.xy + rotated;
    let frame = fret_vertex(world_pos, uv, instance);
    return ParticleVertex(frame.position, frame.point, frame.unit, frame.surface_position, frame.instance,
                          color, rot_shape.zw, mix(atlas.xy, atlas.zw, uv), atlas);
}

fn particle_star_distance(p: vec2<f32>, points: f32) -> f32 {
    let radius = length(p);
    if radius == 0.0 { return -0.45; }
    let sector = 6.28318530718 / points;
    let angle = abs(fract(atan2(p.y, p.x) / sector + 0.5) - 0.5) * sector;
    let outer = vec2<f32>(1.0, 0.0);
    let inner = 0.45 * vec2<f32>(cos(0.5 * sector), sin(0.5 * sector));
    let edge = inner - outer;
    let delta = radius * vec2<f32>(cos(angle), sin(angle)) - outer;
    let nearest = edge * clamp(dot(delta, edge) / dot(edge, edge), 0.0, 1.0);
    return sign(dot(delta, vec2<f32>(edge.y, -edge.x))) * length(delta - nearest);
}

fn particle_distance(p: vec2<f32>, kind: u32, param: f32) -> f32 {
    let r = length(p);
    switch kind {
        case 2u: {
            let thickness = param * 2.0;
            if thickness >= 1.0 { return r - 1.0; }
            return max(r - 1.0, 1.0 - thickness - r);
        }
        case 3u: { return abs(p.x) + abs(p.y) - 1.0; }
        case 4u: { return particle_star_distance(p, param * 32.0); }
        case 6u, 7u: { return max(abs(p.x), abs(p.y)) - 1.0; }
        default: { return r - 1.0; }
    }
}

fn particle_shade(input: ParticleVertex, texel: vec4<f32>) -> vec4<f32> {
    let frame = FretVertex(input.position, input.point, input.unit, input.surface_position, input.instance);
    let item = fret_instances[input.instance];
    let clip = fret_clip_coverage(frame, item.clip);
    let kind = u32(input.style.x);
    let param = fract(input.style.x);
    let p = 2.0 * input.unit - vec2<f32>(1.0);
    let distance = particle_distance(p, kind, param);
    let pixel_aa = max(0.5 * fwidth(distance), 0.00001);
    let softness = clamp(bitcast<f32>(item.payload[0u].z), 0.0, 1.0);
    var coverage = 1.0 - smoothstep(-pixel_aa, pixel_aa, distance);
    switch kind {
        case 0u: { coverage = 1.0 - smoothstep(-max(0.16, softness), pixel_aa, distance); }
        case 2u: { coverage *= select(0.0, 1.0, param > 0.0); }
        case 5u: {
            let falloff = 1.0 - smoothstep(0.0, 1.0, length(p));
            coverage = falloff * falloff;
        }
        default: {}
    }
    let weight = input.color.a * coverage * clip * fret_material_opacity(item);
    let alpha = texel.a * weight;
    // Transfer conversion needs coverage alpha, including for additive particles.
    let output = fret_target_color(vec4<f32>(input.color.rgb * texel.rgb * weight, alpha));
    return vec4<f32>(output.rgb, alpha * (1.0 - input.style.y));
}

@fragment fn fs_main(input: ParticleVertex) -> @location(0) vec4<f32> {
    return particle_shade(input, vec4<f32>(1.0));
}

@fragment fn fs_atlas(input: ParticleVertex) -> @location(0) vec4<f32> {
    let dx = dpdx(input.atlas_uv);
    let dy = dpdy(input.atlas_uv);
    var texel = vec4<f32>(1.0);
    if u32(input.style.x) == 7u {
        let dims = max(vec2<f32>(textureDimensions(particle_atlas, 0)), vec2<f32>(1.0));
        let half_texel = vec2<f32>(0.5) / dims;
        let uv_lo = min(input.atlas_rect.xy, input.atlas_rect.zw);
        let uv_hi = max(input.atlas_rect.xy, input.atlas_rect.zw);
        let center = 0.5 * (uv_lo + uv_hi);
        let clamped_lo = min(uv_lo + half_texel, center);
        let clamped_hi = max(uv_hi - half_texel, center);
        let sample_uv = clamp(input.atlas_uv, clamped_lo, clamped_hi);
        texel = textureSampleGrad(particle_atlas, particle_sampler, sample_uv, dx, dy);
    }
    return particle_shade(input, texel);
}
