//! Optional host-registered custom material recipes for stylized game HUD surfaces.
//!
//! Hosts register these WGSL shaders through Fret's material extension seam rather than
//! adding game-specific shaders to `BUILTIN_WGSL_MANIFEST`.

/// Inline 64-byte uniform buffer compatible with `UiNode::set_material_parameters` and
/// `DrawList::push_material`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaterialUniforms {
    pub bytes: [u8; 64],
    pub len: u8,
}

impl MaterialUniforms {
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Uniform slot descriptor for `.fret` material properties and binary payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaterialUniformSlot {
    pub name: &'static str,
    /// Empty for binary slots written by the host.
    pub fret_property: &'static str,
    pub byte_offset: u8,
    pub byte_len: u8,
}

/// Host-registerable custom material recipe with its aligned uniform table and WGSL source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameMaterialRecipe {
    pub id: &'static str,
    pub payload_bytes: u8,
    pub uniforms: &'static [MaterialUniformSlot],
    pub wgsl: &'static str,
}

/// Aligned 64-byte uniform parameters for [`SEGMENTED_GAUGE`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SegmentedGaugeParams {
    /// Fill fraction in `[0, 1]`.
    pub fill: f32,
    /// Number of discrete gauge cells (`>= 1`).
    pub segments: f32,
    /// Normalized gap width between adjacent segments in `[0, 0.5]`.
    pub gap: f32,
    /// Optional trailing ghost fill in `[0, 1]`.
    pub ghost: f32,
    /// Active segment RGBA color (linear or premultiplied per host pipeline).
    pub fill_color: [f32; 4],
    /// Empty track RGBA color.
    pub track_color: [f32; 4],
    /// Trailing ghost RGBA color.
    pub ghost_color: [f32; 4],
}

impl SegmentedGaugeParams {
    pub fn to_payload(self) -> MaterialUniforms {
        let mut bytes = [0u8; 64];
        write_f32(&mut bytes, 0, finite_clamp(self.fill, 0.0, 0.0, 1.0));
        let segments = if self.segments.is_finite() {
            self.segments.max(1.0)
        } else {
            1.0
        };
        write_f32(&mut bytes, 4, segments);
        write_f32(&mut bytes, 8, finite_clamp(self.gap, 0.0, 0.0, 0.5));
        write_f32(&mut bytes, 12, finite_clamp(self.ghost, 0.0, 0.0, 1.0));
        write_vec4(&mut bytes, 16, self.fill_color);
        write_vec4(&mut bytes, 32, self.track_color);
        write_vec4(&mut bytes, 48, self.ghost_color);
        MaterialUniforms { bytes, len: 64 }
    }
}

/// Aligned 64-byte uniform parameters for [`MASKED_RETICLE`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MaskedReticleParams {
    /// Dynamic reticle spread radius in normalized UV `[0.02, 0.45]`.
    pub spread: f32,
    /// Hairline tick thickness in normalized UV.
    pub thickness: f32,
    /// Hit-marker flash intensity in `[0, 1]`.
    pub hit_flash: f32,
    /// Inner cutout mask radius in normalized UV.
    pub inner_mask: f32,
    /// Primary reticle RGBA color.
    pub reticle_color: [f32; 4],
    /// Hit-confirm flash RGBA color.
    pub hit_color: [f32; 4],
}

impl MaskedReticleParams {
    pub fn to_payload(self) -> MaterialUniforms {
        let mut bytes = [0u8; 64];
        write_f32(&mut bytes, 0, finite_clamp(self.spread, 0.02, 0.02, 0.45));
        write_f32(
            &mut bytes,
            4,
            finite_clamp(self.thickness, 0.002, 0.002, 0.1),
        );
        write_f32(&mut bytes, 8, finite_clamp(self.hit_flash, 0.0, 0.0, 1.0));
        write_f32(
            &mut bytes,
            12,
            finite_clamp(self.inner_mask, 0.0, 0.0, 0.45),
        );
        write_vec4(&mut bytes, 16, self.reticle_color);
        write_vec4(&mut bytes, 32, self.hit_color);
        MaterialUniforms { bytes, len: 48 }
    }
}

/// Aligned 64-byte uniform parameters for [`RADIAL_SWEEP`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RadialSweepParams {
    /// Sweep progress in `[0, 1]` (clockwise from `start_angle_rad`).
    pub progress: f32,
    /// Start angle in radians (`-PI/2` starts at 12 o'clock).
    pub start_angle_rad: f32,
    /// Inner ring radius in normalized UV `[0, 0.49]`.
    pub inner_radius: f32,
    /// Outer ring radius in normalized UV `(inner_radius, 0.5]`.
    pub outer_radius: f32,
    /// Active sweep arc RGBA color.
    pub active_color: [f32; 4],
    /// Background ring RGBA color.
    pub track_color: [f32; 4],
}

impl RadialSweepParams {
    pub fn to_payload(self) -> MaterialUniforms {
        let mut bytes = [0u8; 64];
        let inner = finite_clamp(self.inner_radius, 0.0, 0.0, 0.49);
        let outer = finite_clamp(self.outer_radius, 0.5, inner + 0.01, 0.5);
        write_f32(&mut bytes, 0, finite_clamp(self.progress, 0.0, 0.0, 1.0));
        write_f32(&mut bytes, 4, self.start_angle_rad);
        write_f32(&mut bytes, 8, inner);
        write_f32(&mut bytes, 12, outer);
        write_vec4(&mut bytes, 16, self.active_color);
        write_vec4(&mut bytes, 32, self.track_color);
        MaterialUniforms { bytes, len: 48 }
    }
}

/// Segmented health/stamina/shield gauge with discrete dividers and ghost trail.
pub const SEGMENTED_GAUGE: GameMaterialRecipe = GameMaterialRecipe {
    id: "fret.game.segmented_gauge",
    payload_bytes: 64,
    uniforms: &[
        MaterialUniformSlot {
            name: "fill",
            fret_property: "material-param.float.0",
            byte_offset: 0,
            byte_len: 4,
        },
        MaterialUniformSlot {
            name: "segments",
            fret_property: "material-param.float.4",
            byte_offset: 4,
            byte_len: 4,
        },
        MaterialUniformSlot {
            name: "gap",
            fret_property: "material-param.float.8",
            byte_offset: 8,
            byte_len: 4,
        },
        MaterialUniformSlot {
            name: "ghost",
            fret_property: "material-param.float.12",
            byte_offset: 12,
            byte_len: 4,
        },
        MaterialUniformSlot {
            name: "fill_color",
            fret_property: "material-param.vec4.16",
            byte_offset: 16,
            byte_len: 16,
        },
        MaterialUniformSlot {
            name: "track_color",
            fret_property: "material-param.vec4.32",
            byte_offset: 32,
            byte_len: 16,
        },
        MaterialUniformSlot {
            name: "ghost_color",
            fret_property: "material-param.vec4.48",
            byte_offset: 48,
            byte_len: 16,
        },
    ],
    wgsl: r#"
struct SegmentedGauge {
    fill: f32,
    segments: f32,
    gap: f32,
    ghost: f32,
    fill_color: vec4<f32>,
    track_color: vec4<f32>,
    ghost_color: vec4<f32>,
};

fn fret_segmented_gauge(uv: vec2<f32>, params: SegmentedGauge) -> vec4<f32> {
    let cell = fract(uv.x * max(params.segments, 1.0));
    if (cell > 1.0 - params.gap) {
        return vec4<f32>(0.0);
    }
    if (uv.x <= params.fill) {
        return params.fill_color;
    }
    if (uv.x <= params.ghost) {
        return params.ghost_color;
    }
    return params.track_color;
}
"#,
};

/// Dynamic masked aim reticle with spread ticks and hit-confirm flash.
pub const MASKED_RETICLE: GameMaterialRecipe = GameMaterialRecipe {
    id: "fret.game.masked_reticle",
    payload_bytes: 48,
    uniforms: &[
        MaterialUniformSlot {
            name: "spread",
            fret_property: "material-param.float.0",
            byte_offset: 0,
            byte_len: 4,
        },
        MaterialUniformSlot {
            name: "thickness",
            fret_property: "material-param.float.4",
            byte_offset: 4,
            byte_len: 4,
        },
        MaterialUniformSlot {
            name: "hit_flash",
            fret_property: "material-param.float.8",
            byte_offset: 8,
            byte_len: 4,
        },
        MaterialUniformSlot {
            name: "inner_mask",
            fret_property: "material-param.float.12",
            byte_offset: 12,
            byte_len: 4,
        },
        MaterialUniformSlot {
            name: "reticle_color",
            fret_property: "material-param.vec4.16",
            byte_offset: 16,
            byte_len: 16,
        },
        MaterialUniformSlot {
            name: "hit_color",
            fret_property: "material-param.vec4.32",
            byte_offset: 32,
            byte_len: 16,
        },
    ],
    wgsl: r#"
struct MaskedReticle {
    spread: f32,
    thickness: f32,
    hit_flash: f32,
    inner_mask: f32,
    reticle_color: vec4<f32>,
    hit_color: vec4<f32>,
};

fn fret_masked_reticle(uv: vec2<f32>, params: MaskedReticle) -> vec4<f32> {
    let p = uv - vec2<f32>(0.5, 0.5);
    let r = length(p);
    if (r < params.inner_mask || r > params.spread + 0.12) {
        return vec4<f32>(0.0);
    }
    let on_cross = (abs(p.x) < params.thickness && abs(p.y) >= params.spread)
        || (abs(p.y) < params.thickness && abs(p.x) >= params.spread);
    if (!on_cross) {
        return vec4<f32>(0.0);
    }
    return mix(params.reticle_color, params.hit_color, clamp(params.hit_flash, 0.0, 1.0));
}
"#,
};

/// Radial ring sweep for ability cooldowns, hold rings, and stamina wheels.
pub const RADIAL_SWEEP: GameMaterialRecipe = GameMaterialRecipe {
    id: "fret.game.radial_sweep",
    payload_bytes: 48,
    uniforms: &[
        MaterialUniformSlot {
            name: "progress",
            fret_property: "material-param.float.0",
            byte_offset: 0,
            byte_len: 4,
        },
        MaterialUniformSlot {
            name: "start_angle_rad",
            fret_property: "material-param.float.4",
            byte_offset: 4,
            byte_len: 4,
        },
        MaterialUniformSlot {
            name: "inner_radius",
            fret_property: "material-param.float.8",
            byte_offset: 8,
            byte_len: 4,
        },
        MaterialUniformSlot {
            name: "outer_radius",
            fret_property: "material-param.float.12",
            byte_offset: 12,
            byte_len: 4,
        },
        MaterialUniformSlot {
            name: "active_color",
            fret_property: "material-param.vec4.16",
            byte_offset: 16,
            byte_len: 16,
        },
        MaterialUniformSlot {
            name: "track_color",
            fret_property: "material-param.vec4.32",
            byte_offset: 32,
            byte_len: 16,
        },
    ],
    wgsl: r#"
struct RadialSweep {
    progress: f32,
    start_angle_rad: f32,
    inner_radius: f32,
    outer_radius: f32,
    active_color: vec4<f32>,
    track_color: vec4<f32>,
};

fn fret_radial_sweep(uv: vec2<f32>, params: RadialSweep) -> vec4<f32> {
    let p = uv - vec2<f32>(0.5, 0.5);
    let r = length(p);
    if (r < params.inner_radius || r > params.outer_radius) {
        return vec4<f32>(0.0);
    }
    let tau = 6.28318530718;
    let angle = atan2(p.y, p.x) - params.start_angle_rad;
    let norm = fract((angle + tau) / tau);
    if (norm <= params.progress) {
        return params.active_color;
    }
    return params.track_color;
}
"#,
};

/// The 16-byte vertex-pulling payload for [`UI_PARTICLES`].
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct UiParticlesParams {
    /// Index of the first 64-byte particle in the bound storage buffer.
    pub base_particle: u32,
    pub particle_count: u32,
    /// Optional additional edge fade for soft discs in normalized radius units.
    pub softness: f32,
    /// Host time in seconds available to shader extensions. Flipbooks use particle age.
    pub time: f32,
}

impl UiParticlesParams {
    pub fn to_payload(self) -> MaterialUniforms {
        let mut bytes = [0; 64];
        bytes[0..4].copy_from_slice(&self.base_particle.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.particle_count.to_le_bytes());
        write_f32(&mut bytes, 8, self.softness.clamp(0.0, 1.0));
        write_f32(&mut bytes, 12, self.time);
        MaterialUniforms { bytes, len: 16 }
    }
}

pub const UI_PARTICLES_PARAMS: &[MaterialUniformSlot] = &[
    MaterialUniformSlot {
        name: "base_particle",
        fret_property: "",
        byte_offset: 0,
        byte_len: 4,
    },
    MaterialUniformSlot {
        name: "particle_count",
        fret_property: "",
        byte_offset: 4,
        byte_len: 4,
    },
    MaterialUniformSlot {
        name: "softness",
        fret_property: "material-param.float.8",
        byte_offset: 8,
        byte_len: 4,
    },
    MaterialUniformSlot {
        name: "time",
        fret_property: "material-param.float.12",
        byte_offset: 12,
        byte_len: 4,
    },
];

/// Vertex-pulled UI particles with mixed alpha and additive blending.
///
/// Prefix `wgsl` with [`fret_render::QUAD_SHADER_PRELUDE`]. Register `vs_main`
/// and `fs_main` as a shader-clipped, nonbatchable triangle list with premultiplied
/// alpha blending. Bind the [`crate::particles::ParticleGpuInstance`] stream as
/// read-only vertex storage at group 1, binding 0. `fs_main` draws flipbooks as
/// tinted quads. Select `fs_atlas` to sample flipbook frames from a premultiplied
/// color texture and sampler at group 2, bindings 0 and 1. Use a texture view that
/// supplies linear RGB, such as an sRGB view for an sRGB atlas.
///
/// For a software renderer, use [`crate::particles::UiParticlePool::emit_draw_list`].
pub const UI_PARTICLES: GameMaterialRecipe = GameMaterialRecipe {
    id: "fret.game.ui_particles",
    payload_bytes: 16,
    uniforms: UI_PARTICLES_PARAMS,
    wgsl: include_str!("particles/ui_particles.wgsl"),
};

/// All optional stylized game HUD material recipes.
pub const GAME_MATERIAL_RECIPES: &[GameMaterialRecipe] =
    &[SEGMENTED_GAUGE, MASKED_RETICLE, RADIAL_SWEEP, UI_PARTICLES];

#[inline]
fn finite_clamp(value: f32, default: f32, min: f32, max: f32) -> f32 {
    let value = if value.is_finite() { value } else { default };
    value.clamp(min, max)
}

fn write_f32(dst: &mut [u8; 64], offset: usize, value: f32) {
    let bits = if value.is_finite() { value } else { 0.0 }.to_le_bytes();
    dst[offset..offset + 4].copy_from_slice(&bits);
}

fn write_vec4(dst: &mut [u8; 64], offset: usize, values: [f32; 4]) {
    for (index, value) in values.into_iter().enumerate() {
        write_f32(dst, offset + index * 4, value);
    }
}
