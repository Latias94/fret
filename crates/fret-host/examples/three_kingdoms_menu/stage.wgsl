// Fullscreen GPU stylized stage for Three Kingdoms P5R Menu Showcase.
// Drives:
//   mode 0.0 -> Live Overworld Map (Changbanpo tactical terrain, pine ridges, pulsing beacon)
//   mode 1.0 -> Map + Diagonal Crimson Curtain Sweep
//   mode 2.0 -> P5R Crimson Graphic Stage (shifting crimson slash, halftone margins, radial speedlines)
//   mode 3.0 -> Sub-screen Split Graphic Stage (deep ink + hero-accented diagonal slash + sparks)
// Plus overlays:
//   shatter_alpha -> Procedural spiderweb glass shatter cracks centered at Zhao Yun's spear tip
//   flash_alpha   -> Impact exposure white flash
//   skill_burst   -> Live diagonal slash + golden sparks when demoing a skill in 02 战法

struct StageUniforms {
    resolution_time: vec4<f32>,   // xy = pixel size, z = elapsed seconds, w = mode (0..3)
    transition: vec4<f32>,        // x = curtain_progress (0..1), y = band_offset_px, z = speedlines_alpha, w = halftone_alpha
    impact: vec4<f32>,            // x = shatter_alpha, y = flash_alpha, z = skill_burst (0..1), w = hero_theme_idx (0..3)
    accent: vec4<f32>,            // rgb = primary hero crimson/scarlet, a = secondary darker slash mix
}

@group(0) @binding(0) var<uniform> u: StageUniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    // Fullscreen triangle covering NDC [-1, 1]
    var p = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    let xy = p[idx];
    var out: VsOut;
    out.pos = vec4<f32>(xy, 0.0, 1.0);
    // Top-left UV (0,0) -> Bottom-right (1,1)
    out.uv = vec2<f32>(xy.x * 0.5 + 0.5, 0.5 - xy.y * 0.5);
    return out;
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(2.2));
}

fn sd_segment(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let pa = p - a;
    let ba = b - a;
    let h = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-6), 0.0, 1.0);
    return length(pa - ba * h);
}

fn sd_triangle(p: vec2<f32>, p0: vec2<f32>, p1: vec2<f32>, p2: vec2<f32>) -> f32 {
    let e0 = p1 - p0; let e1 = p2 - p1; let e2 = p0 - p2;
    let v0 = p - p0;  let v1 = p - p1;  let v2 = p - p2;
    let pq0 = v0 - e0 * clamp(dot(v0, e0) / dot(e0, e0), 0.0, 1.0);
    let pq1 = v1 - e1 * clamp(dot(v1, e1) / dot(e1, e1), 0.0, 1.0);
    let pq2 = v2 - e2 * clamp(dot(v2, e2) / dot(e2, e2), 0.0, 1.0);
    let s = sign(e0.x * e2.y - e0.y * e2.x);
    let d = min(
        min(vec2<f32>(dot(pq0, pq0), s * (v0.x * e0.y - v0.y * e0.x)),
            vec2<f32>(dot(pq1, pq1), s * (v1.x * e1.y - v1.y * e1.x))),
        vec2<f32>(dot(pq2, pq2), s * (v2.x * e2.y - v2.y * e2.x)),
    );
    return -sqrt(d.x) * sign(d.y);
}

fn render_overworld(uv: vec2<f32>, t: f32) -> vec3<f32> {
    // Stylized Three Kingdoms tactical Changbanpo terrain
    let grass_top = vec3<f32>(0.18, 0.23, 0.16);
    let grass_bot = vec3<f32>(0.32, 0.35, 0.22);
    var col = mix(grass_top, grass_bot, uv.y);

    // Soft contour elevation bands
    let hill_wave = sin(uv.x * 5.2 + 0.6) * 0.06 + cos(uv.y * 4.4 - 0.5) * 0.05;
    let contour = smoothstep(0.015, 0.0, abs(fract((uv.y + hill_wave) * 6.0) - 0.5) - 0.47);
    col = mix(col, vec3<f32>(0.38, 0.42, 0.28), contour * 0.14);

    // Winding sandy Changbanpo north road
    let road_y = 0.34 + 0.28 * uv.x + 0.06 * sin(uv.x * 5.5);
    let road_d = abs(uv.y - road_y);
    let road_mask = smoothstep(0.075, 0.060, road_d);
    let road_edge = smoothstep(0.088, 0.074, road_d) * (1.0 - road_mask);
    col = mix(col, vec3<f32>(0.42, 0.34, 0.23), road_edge * 0.7);
    col = mix(col, vec3<f32>(0.56, 0.45, 0.32), road_mask);

    // Stylized pine trees with subtle wind sway
    let aspect = u.resolution_time.x / max(u.resolution_time.y, 1.0);
    let p_asp = vec2<f32>(uv.x * aspect, uv.y);
    var trees = array<vec2<f32>, 8>(
        vec2<f32>(0.125, 0.22), vec2<f32>(0.25, 0.19), vec2<f32>(0.79, 0.25),
        vec2<f32>(0.88, 0.33),  vec2<f32>(0.19, 0.79), vec2<f32>(0.72, 0.82),
        vec2<f32>(0.62, 0.18),  vec2<f32>(0.36, 0.84)
    );
    let sway = sin(t * 1.9 + uv.x * 8.0) * 0.004;
    for (var i = 0; i < 8; i = i + 1) {
        let c = vec2<f32>(trees[i].x * aspect, trees[i].y);
        let d = sd_triangle(
            p_asp,
            c + vec2<f32>(sway, -0.085),
            c + vec2<f32>(-0.048, 0.025),
            c + vec2<f32>( 0.048, 0.025),
        );
        let tree_m = smoothstep(0.006, 0.0, d);
        col = mix(col, vec3<f32>(0.10, 0.18, 0.12), tree_m * 0.94);
    }

    // Subtle drifting mist wisps
    let mist = sin((uv.x + t * 0.025) * 6.0) * sin((uv.y - t * 0.01) * 4.0) * 0.5 + 0.5;
    col = mix(col, vec3<f32>(0.78, 0.80, 0.72), mist * 0.07);

    // Pulsing vanguard beacon at Changbanpo waypoint
    let beacon_pos = vec2<f32>(0.445 * aspect, 0.55);
    let bd = length(p_asp - beacon_pos);
    let pulse_r = 0.022 + 0.032 * fract(t * 0.75);
    let pulse_ring = smoothstep(0.005, 0.0, abs(bd - pulse_r)) * (1.0 - fract(t * 0.75));
    col = mix(col, vec3<f32>(0.98, 0.86, 0.45), pulse_ring * 0.85);
    col = mix(col, vec3<f32>(0.96, 0.92, 0.82), smoothstep(0.022, 0.018, bd));
    col = mix(col, vec3<f32>(0.86, 0.09, 0.22), smoothstep(0.013, 0.009, bd));

    return col;
}

fn render_crimson_stage(uv: vec2<f32>, px: vec2<f32>, t: f32) -> vec3<f32> {
    let base_red = u.accent.rgb;
    let dark_red = base_red * vec3<f32>(0.84, 0.72, 0.80);

    // Clean graphic darker crimson diagonal slash (matches P5R v5!)
    let offset_u = u.transition.y / max(u.resolution_time.x, 1.0);
    // Left boundary: x from 0.14 at top -> 0.0 at bottom; Right boundary: 0.51 at top -> 0.385 at bottom
    let left_edge = mix(0.14, -0.02, uv.y) + offset_u;
    let right_edge = mix(0.51, 0.385, uv.y) + offset_u;
    let aa = 1.5 / max(u.resolution_time.x, 1.0);
    let slash = smoothstep(left_edge - aa, left_edge + aa, uv.x)
              * (1.0 - smoothstep(right_edge - aa, right_edge + aa, uv.x));
    var col = mix(base_red, dark_red, slash);

    // Crisp subtle halftone dots on left and right margins
    let ht_alpha = u.transition.w;
    if ht_alpha > 0.005 {
        if uv.x < 0.33 || uv.x > 0.84 {
            let cell = fract(px / 14.0) - 0.5;
            let dot_d = length(cell * 14.0);
            let dot_m = smoothstep(1.9, 1.2, dot_d);
            col = mix(col, vec3<f32>(0.09, 0.02, 0.05), dot_m * 0.10 * ht_alpha);
        }
    }

    // Radiating white manga speedlines centered at spear impact point (0.26, 0.71)
    let sl_alpha = u.transition.z;
    if sl_alpha > 0.005 {
        let origin = vec2<f32>(0.26 * u.resolution_time.x, 0.71 * u.resolution_time.y);
        let delta = px - origin;
        let dist = length(delta);
        if dist > 125.0 {
            let angle = atan2(delta.y, delta.x);
            // 36 crisp angular rays with gentle organic shimmer
            let sector = angle * (18.0 / 3.14159265) + sin(t * 1.1) * 0.04;
            let ray_id = floor(sector);
            let frac_a = abs(fract(sector) - 0.5);
            let width_scale = select(0.015, 0.032, fract(ray_id * 0.3333) < 0.34);
            let ray = smoothstep(width_scale, width_scale * 0.35, frac_a);
            let fade_in = smoothstep(125.0, 210.0, dist);
            col = mix(col, vec3<f32>(1.0, 0.98, 0.95), ray * fade_in * 0.30 * sl_alpha);
        }
    }

    return col;
}

fn render_subscreen_stage(uv: vec2<f32>, px: vec2<f32>, t: f32) -> vec3<f32> {
    // Deep ink obsidian right workspace + vivid hero crimson diagonal left showcase column (like gif7 equip!)
    let ink = vec3<f32>(0.065, 0.050, 0.085);
    let red = u.accent.rgb;
    let slant_x = mix(0.42, 0.31, uv.y);
    let aa = 1.5 / max(u.resolution_time.x, 1.0);
    let left_red = 1.0 - smoothstep(slant_x - aa, slant_x + aa, uv.x);
    var col = mix(ink, red, left_red);

    // Crisp razor-white + crimson accent stripe along the diagonal split
    let stripe_d = abs(uv.x - (slant_x + 0.012));
    let stripe_w = smoothstep(0.005, 0.002, stripe_d);
    col = mix(col, vec3<f32>(0.98, 0.95, 0.89), stripe_w * 0.92);

    // Subtle right-edge crimson diagonal barber stripes (exact gif7 studio detail!)
    if uv.x > 0.965 {
        let diag = fract((px.x + px.y) / 18.0);
        let bar = smoothstep(0.45, 0.5, diag);
        col = mix(col, red * 0.85, bar * 0.65);
    }

    // Subtle halftone on left red column
    if uv.x < slant_x {
        let cell = fract(px / 14.0) - 0.5;
        let dot_m = smoothstep(1.9, 1.2, length(cell * 14.0));
        col = mix(col, vec3<f32>(0.08, 0.02, 0.05), dot_m * 0.11);
    }

    // Live Skill Demo Slash Burst VFX (when player triggers [演武演示] in 02 战法!)
    let burst = u.impact.z;
    if burst > 0.005 {
        let slash_line = abs((uv.y - 0.55) + (uv.x - 0.35) * 0.65);
        let beam = smoothstep(0.08 * burst, 0.005, slash_line) * burst;
        let glow = smoothstep(0.24 * burst, 0.02, slash_line) * burst * 0.45;
        col = mix(col, vec3<f32>(1.0, 0.88, 0.42), glow);
        col = mix(col, vec3<f32>(1.0, 0.99, 0.94), beam);
        // Animated spark streaks
        let spark_a = atan2(uv.y - 0.48, uv.x - 0.25);
        let spark_r = length(uv - vec2<f32>(0.25, 0.48));
        let rays = smoothstep(0.06, 0.01, abs(fract(spark_a * 4.0 + t * 2.0) - 0.5))
                 * smoothstep(0.55, 0.05, spark_r) * burst;
        col = mix(col, vec3<f32>(1.0, 0.92, 0.55), rays * 0.7);
    }

    return col;
}

fn render_glass_shatter(px: vec2<f32>, alpha: f32) -> f32 {
    if alpha <= 0.005 {
        return 0.0;
    }
    // Centered right at Zhao Yun's spear tip!
    let center = vec2<f32>(0.245 * u.resolution_time.x, 0.695 * u.resolution_time.y);
    let d = px - center;
    let r = length(d);
    let ang = atan2(d.y, d.x);

    // 11 irregular radial fracture lines
    var crack = 0.0;
    var angles = array<f32, 11>(
        0.14, 0.59, 1.19, 1.82, 2.48, 3.05, -2.65, -2.01, -1.29, -0.61, -0.14
    );
    for (var i = 0; i < 11; i = i + 1) {
        let a = angles[i];
        let dir = vec2<f32>(cos(a), sin(a));
        let max_len = select(310.0, 480.0, (i % 2) == 0);
        let seg_d = sd_segment(px, center, center + dir * max_len);
        crack = max(crack, smoothstep(2.2, 0.7, seg_d));
    }

    // 4 concentric spiderweb fracture rings with angular polygonal jitter
    var radii = array<f32, 4>(58.0, 128.0, 226.0, 355.0);
    for (var ri = 0; ri < 4; ri = ri + 1) {
        let jitter = sin(ang * 5.5 + f32(ri) * 1.9) * (7.0 + f32(ri) * 4.5);
        let ring_d = abs(r - (radii[ri] + jitter));
        let thick = select(1.1, 1.7, ri < 2);
        crack = max(crack, smoothstep(thick, thick * 0.3, ring_d) * 0.85);
    }
    return crack * alpha;
}

@fragment fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let uv = in.uv;
    let px = uv * u.resolution_time.xy;
    let t = u.resolution_time.z;
    let mode = u.resolution_time.w;

    var col_srgb = vec3<f32>(0.08, 0.05, 0.08);
    if mode < 0.5 {
        col_srgb = render_overworld(uv, t);
    } else if mode < 1.5 {
        let map_col = render_overworld(uv, t);
        let p = u.transition.x;
        // Bold crimson curtain sweeping diagonally right-to-left across the overworld map
        let edge = mix(1.25, -0.25, p) + (1.0 - uv.y) * 0.16;
        let aa = 2.0 / max(u.resolution_time.x, 1.0);
        let curtain = smoothstep(edge - aa, edge + aa, uv.x);
        col_srgb = mix(map_col, u.accent.rgb, curtain * 0.78);
    } else if mode < 2.5 {
        col_srgb = render_crimson_stage(uv, px, t);
    } else {
        col_srgb = render_subscreen_stage(uv, px, t);
    }

    // Spiderweb glass shatter cracks + white impact flash
    let crack = render_glass_shatter(px, u.impact.x);
    col_srgb = mix(col_srgb, vec3<f32>(1.0, 0.99, 0.96), crack);
    col_srgb = mix(col_srgb, vec3<f32>(1.0, 0.99, 0.97), clamp(u.impact.y, 0.0, 1.0));

    return vec4<f32>(srgb_to_linear(col_srgb), 1.0);
}
