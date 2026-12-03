@vertex fn vs_main(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> FretVertex {
    return fret_quad_vertex(v, i, 0.0);
}

fn hue_srgb(hue: f32) -> vec3f {
    let sector = fract(hue + vec3f(0.0, 2.0 / 3.0, 1.0 / 3.0)) * 6.0;
    return clamp(abs(sector - 3.0) - 1.0, vec3f(0.0), vec3f(1.0));
}

const LMS_TO_RGB = array<vec3f, 3>(
    vec3f(4.0767416621, -3.3077115913, 0.2309699292),
    vec3f(-1.2684380046, 2.6097574011, -0.3413193965),
    vec3f(-0.0041960863, -0.7034186147, 1.7076147010),
);

fn linear_rgb(lightness: f32, chroma: f32, direction: vec3f) -> vec3f {
    let lms = lightness + chroma * direction;
    let cube = lms * lms * lms;
    return vec3f(dot(LMS_TO_RGB[0], cube), dot(LMS_TO_RGB[1], cube), dot(LMS_TO_RGB[2], cube));
}

fn gamut_step(lightness: f32, chroma: f32, direction: vec3f, weights: vec3f, boundary: f32) -> vec2f {
    let lms = lightness + chroma * direction;
    let squared = lms * lms;
    let value = dot(weights, squared * lms) - boundary;
    let slope = dot(weights, 3.0 * direction * squared);
    let curvature = dot(weights, 6.0 * direction * direction * lms);
    let factor = slope / (slope * slope - 0.5 * value * curvature);
    return vec2f(-value * factor, factor);
}

fn soft_min(a: f32, b: f32, power: f32) -> f32 {
    let low = min(a, b);
    return low / pow(1.0 + pow(low / max(a, b), power), 1.0 / power);
}

// Ottosson's OKHSL mapping, using the same chroma fits and toe as fret-inspector.
fn okhsl_rgb(hue: f32, saturation: f32, tone: f32) -> vec3f {
    if tone <= 0.0 || tone >= 1.0 {
        return vec3f(tone);
    }
    let lightness = (tone * (tone + 0.206)) / ((1.206 / 1.03) * (tone + 0.03));
    if saturation <= 0.0 {
        return vec3f(lightness * lightness * lightness);
    }
    let angle = hue * 6.283185307;
    let a = cos(angle);
    let b = sin(angle);
    let direction = vec3f(
        0.3963377774 * a + 0.2158037573 * b,
        -0.1055613458 * a - 0.0638541728 * b,
        -0.0894841775 * a - 1.2914855480 * b,
    );
    var channel = 2u;
    var cusp_s = 1.35733652 + a * (-0.00915799 - 0.50559606 * a + 0.00692167 * b) - 1.15130210 * b;
    if -1.88170328 * a - 0.80936493 * b > 1.0 {
        channel = 0u;
        cusp_s = 1.19086277 + a * (1.76576728 + 0.75515197 * a + 0.56771245 * b) + 0.59662641 * b;
    } else if 1.81444104 * a - 1.19445276 * b > 1.0 {
        channel = 1u;
        cusp_s = 0.73956515 + a * (-0.45954404 + 0.12541070 * a + 0.14503204 * b) + 0.08285427 * b;
    }
    for (var i = 0u; i < 3u; i++) {
        cusp_s += gamut_step(1.0, cusp_s, direction, LMS_TO_RGB[channel], 0.0).x;
    }
    let cusp = linear_rgb(1.0, cusp_s, direction);
    let cusp_l = pow(1.0 / max(max(cusp.r, cusp.g), cusp.b), 1.0 / 3.0);
    let triangle = min(lightness * cusp_s, (1.0 - lightness) * cusp_l * cusp_s / (1.0 - cusp_l));
    var limit = triangle;
    if lightness > cusp_l {
        for (var i = 0u; i < 3u; i++) {
            var correction = 1e10;
            for (var component = 0u; component < 3u; component++) {
                let step = gamut_step(lightness, limit, direction, LMS_TO_RGB[component], 1.0);
                if step.y > 0.0 {
                    correction = min(correction, step.x);
                }
            }
            if correction < 1e10 {
                limit += correction;
            }
        }
    }
    let mid_s = 0.11516993 + 1.0 / (7.44778970 + 4.15901240 * b
        + a * (-2.19557347 + 1.75198401 * b
        + a * (-2.13704948 - 10.02301043 * b
        + a * (-4.24894561 + 5.38770819 * b + 4.69891013 * a))));
    let mid_t = 0.11239642 + 1.0 / (1.61320320 - 0.68124379 * b
        + a * (0.40370612 + 0.90148123 * b
        + a * (-0.27087943 + 0.61223990 * b
        + a * (0.00299215 - 0.45399568 * b - 0.14661872 * a))));
    let soft = soft_min(lightness * 0.4, (1.0 - lightness) * 0.8, 2.0);
    let mid = 0.9 * (limit / triangle) * soft_min(lightness * mid_s, (1.0 - lightness) * mid_t, 4.0);
    var t = saturation / 0.8;
    var k = 0.8 * soft;
    var chroma = t * k / (1.0 - (1.0 - k / mid) * t);
    if saturation >= 0.8 {
        t = (saturation - 0.8) / 0.2;
        k = 0.3125 * mid * mid / soft;
        chroma = mid + t * k / (1.0 - (1.0 - k / (limit - mid)) * t);
    }
    return clamp(linear_rgb(lightness, chroma, direction), vec3f(0.0), vec3f(1.0));
}

fn workbench_color(item: FretMaterialInstance, params: vec4f, uv: vec2f) -> vec3f {
    if params.x == 1.0 {
        return okhsl_rgb(params.y / 360.0, uv.x, 1.0 - uv.y);
    }
    if params.x == 2.0 {
        if params.y == 1.0 {
            return okhsl_rgb(uv.x, 0.95, 0.66);
        }
        return fret_srgb_to_linear(hue_srgb(uv.x));
    }
    if params.x == 3.0 {
        let base = fret_material_payload_vec4(item, 1u).rgb;
        let checker = (u32(uv.x * 24.0) + u32(uv.y * 2.0)) % 2u;
        return mix(vec3f(select(0.32, 0.60, checker == 0u)), base, uv.x);
    }
    return fret_srgb_to_linear((1.0 - uv.y) * mix(vec3f(1.0), hue_srgb(params.y / 360.0), uv.x));
}

@fragment fn fs_main(input: FretVertex) -> @location(0) vec4f {
    let item = fret_instances[input.instance];
    let coverage = fret_clip_coverage(input, item.clip) * fret_material_opacity(item);
    let params = fret_material_payload_vec4(item, 0u);
    let uv = clamp(input.unit, vec2f(0.0), vec2f(1.0));
    var linear: vec3f;
    if params.z == 1.0 {
        linear = workbench_color(item, params, uv);
    } else {
        var srgb = (1.0 - uv.y) * mix(vec3f(1.0), hue_srgb(params.x / 360.0), uv.x);
        if params.y == 1.0 {
            srgb = hue_srgb(uv.x);
        }
        // Round half-bytes up as in the gallery's legacy hex model.
        linear = fret_srgb_to_linear(floor(srgb * 255.0 + 0.501) / 255.0);
    }
    return fret_target_color(vec4f(linear * coverage, coverage));
}
