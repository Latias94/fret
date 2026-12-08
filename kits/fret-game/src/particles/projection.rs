use fret_render::{
    Affine2d, BorderWidths, Color, Corners, DrawCmd, DrawList, MaterialId, QuadPaint, Rect,
    TextureId, TexturePaint, UvRect,
};

use super::{Particle, ParticleBlend, ParticleShape, UiParticlePool, finite, spawn::lerp};
use crate::{materials::UiParticlesParams, seconds, unit, valid_rect};

/// Vertex-pulling record stored as 16 little-endian 32-bit words.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParticleGpuInstance {
    /// Center X and Y, width, and height in logical pixels.
    pub pos_size: [f32; 4],
    /// Rotation cosine and sine, packed shape, and additive weight.
    pub rot_shape: [f32; 4],
    /// Straight linear RGBA.
    pub color: [f32; 4],
    /// Min and max UV of the current atlas frame.
    pub uv_rect: [f32; 4],
}

const _: () = assert!(size_of::<ParticleGpuInstance>() == 64);

impl ParticleGpuInstance {
    pub fn to_bytes(&self) -> [u8; 64] {
        let mut bytes = [0; 64];
        let values = self
            .pos_size
            .into_iter()
            .chain(self.rot_shape)
            .chain(self.color)
            .chain(self.uv_rect);
        for (word, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(values) {
            *word = value.to_le_bytes();
        }
        bytes
    }
}

impl UiParticlePool {
    /// Append oldest-to-newest records. Reserve 64 bytes per slot for allocation-free uploads.
    pub fn append_gpu_bytes(&self, bytes: &mut Vec<u8>) -> u32 {
        bytes.reserve(self.active_count() * size_of::<ParticleGpuInstance>());
        for particle in self.particles() {
            bytes.extend_from_slice(&particle.gpu_instance().to_bytes());
        }
        self.active_count() as u32
    }

    /// Record one triangle-list draw using [`crate::materials::UI_PARTICLES`]. `bounds`
    /// encloses the projected quads for culling. `base_particle` is a 64-byte record
    /// index into the host's storage binding. Reuse a warmed draw list to retain capacity.
    pub fn emit_vertex_pulled_material(
        &self,
        list: &mut DrawList,
        bounds: Rect,
        material: MaterialId,
        base_particle: u32,
        opacity: f32,
    ) -> bool {
        let Ok(particle_count) = u32::try_from(self.active_count()) else {
            return false;
        };
        let Some(vertex_count) = particle_count.checked_mul(6) else {
            return false;
        };
        if vertex_count == 0 || !has_area(bounds) {
            return false;
        }
        let params = UiParticlesParams {
            base_particle,
            particle_count,
            ..Default::default()
        };
        list.push_material(
            bounds,
            material,
            params.to_payload().as_bytes(),
            unit(opacity),
            vertex_count,
        );
        true
    }

    /// Emit portable alpha-composited quads and sprites, returning the number of
    /// particles drawn. Rounded quads approximate soft discs, glows, and stars.
    pub fn emit_draw_list(
        &self,
        list: &mut DrawList,
        texture: Option<TextureId>,
        opacity: f32,
    ) -> usize {
        let opacity = unit(opacity);
        let mut draws = 0;
        for particle in self.particles() {
            let instance = particle.gpu_instance();
            let [r, g, b, a] = instance.color;
            if a * opacity == 0.0 {
                continue;
            }
            let [x, y, width, height] = instance.pos_size;
            if !has_area(Rect::new(x - width * 0.5, y - height * 0.5, width, height)) {
                continue;
            }
            let shape = particle.particle_shape;
            let round = matches!(
                shape,
                ParticleShape::SoftDisc
                    | ParticleShape::HardDisc
                    | ParticleShape::Ring { .. }
                    | ParticleShape::Star { .. }
                    | ParticleShape::Glow
            );
            let color = Color::from_linear(r, g, b, a);
            let (bounds, transform) =
                instance.fallback_geometry(round, shape == ParticleShape::Diamond);
            if let Some(transform) = transform {
                list.push_transform(transform.matrix());
            }
            if let Some(texture) = texture
                .filter(|_| matches!(shape, ParticleShape::Flipbook { .. } | ParticleShape::Quad))
            {
                let [u0, v0, u1, v1] = instance.uv_rect;
                list.push_sprite(
                    bounds,
                    texture,
                    UvRect { u0, v0, u1, v1 },
                    color.modulate_alpha(opacity),
                    TexturePaint::default(),
                );
            } else {
                let radius = if round {
                    bounds.width.min(bounds.height) * 0.5
                } else {
                    0.0
                };
                let (fill, border, border_color) = match shape {
                    ParticleShape::Ring { thickness } if unit(thickness) < 1.0 => (
                        Color::TRANSPARENT,
                        BorderWidths::all(radius * unit(thickness)),
                        color,
                    ),
                    _ => (color, BorderWidths::default(), Color::TRANSPARENT),
                };
                let paint = QuadPaint {
                    border_color,
                    corners: Corners::all(radius),
                    decoration: None,
                };
                list.push_quad(bounds, fill, border, opacity, paint);
            }
            if transform.is_some() {
                list.push(DrawCmd::PopTransform);
            }
            draws += 1;
        }
        draws
    }
}

impl Particle {
    fn gpu_instance(&self) -> ParticleGpuInstance {
        let progress = self.progress();
        let look = if self.static_flash { 0.0 } else { progress };
        let width = seconds(self.size * self.size_curve.evaluate(look));
        let height = seconds(width / seconds(self.aspect_ratio));
        let mut color = self.color_curve.evaluate(look);
        if self.static_flash {
            color[3] *= 1.0 - progress;
        }
        let [vx, vy] = self.velocity;
        let heading = if self.align_to_velocity && (vx != 0.0 || vy != 0.0) {
            vy.atan2(vx)
        } else {
            0.0
        };
        let (sin, cos) = (finite(self.rotation_rad) + heading).sin_cos();
        let [x, y] = self.position;
        let age = if self.static_flash { 0.0 } else { self.age() };
        ParticleGpuInstance {
            pos_size: [x, y, width, height],
            rot_shape: [
                cos,
                sin,
                self.particle_shape.packed(),
                f32::from(self.blend == ParticleBlend::Additive),
            ],
            color,
            uv_rect: self.particle_shape.frame_uv(age),
        }
    }
}

impl ParticleGpuInstance {
    fn fallback_geometry(self, round: bool, diamond: bool) -> (Rect, Option<Affine2d>) {
        let [x, y, width, height] = self.pos_size;
        let [cos, sin, ..] = self.rot_shape;
        let rotate = |[u, v]: [f32; 2]| [cos * u - sin * v, sin * u + cos * v];
        if diamond || (round && width != height) {
            let (u, v) = if diamond {
                ([width * 0.5, height * 0.5], [-width * 0.5, height * 0.5])
            } else {
                ([width, 0.0], [0.0, height])
            };
            let transform = Affine2d::from_cols(rotate(u), rotate(v), [x, y]);
            (Rect::new(-0.5, -0.5, 1.0, 1.0), Some(transform))
        } else if cos == 1.0 && sin == 0.0 {
            (
                Rect::new(x - width * 0.5, y - height * 0.5, width, height),
                None,
            )
        } else {
            let transform = Affine2d::from_cols([cos, sin], [-sin, cos], [x, y]);
            (
                Rect::new(-width * 0.5, -height * 0.5, width, height),
                Some(transform),
            )
        }
    }
}

impl ParticleShape {
    // The integer part selects the WGSL contour. The fraction carries its shape parameter.
    fn packed(self) -> f32 {
        match self {
            Self::SoftDisc => 0.0,
            Self::HardDisc => 1.0,
            Self::Ring { thickness } => 2.0 + unit(thickness) * 0.5,
            Self::Diamond => 3.0,
            Self::Star { points } => 4.0 + f32::from(points.clamp(3, 16)) / 32.0,
            Self::Glow => 5.0,
            Self::Quad => 6.0,
            Self::Flipbook { .. } => 7.0,
        }
    }

    fn frame_uv(self, age: f32) -> [f32; 4] {
        let Self::Flipbook {
            uv_rect,
            cols,
            rows,
            fps,
            looping,
        } = self
        else {
            return [0.0, 0.0, 1.0, 1.0];
        };
        let [u0, v0, u1, v1] = uv_rect;
        if !uv_rect.into_iter().all(f32::is_finite) {
            return [0.0, 0.0, 1.0, 1.0];
        }
        let cols = u32::from(cols.max(1));
        let rows = u32::from(rows.max(1));
        let count = cols * rows;
        let elapsed_frames = (f64::from(age) * f64::from(seconds(fps))).floor();
        let index = if looping {
            (elapsed_frames % f64::from(count)) as u32
        } else {
            (elapsed_frames as u32).min(count - 1)
        };
        let col = index % cols;
        let row = index / cols;
        [
            lerp(u0, u1, col as f32 / cols as f32),
            lerp(v0, v1, row as f32 / rows as f32),
            lerp(u0, u1, (col + 1) as f32 / cols as f32),
            lerp(v0, v1, (row + 1) as f32 / rows as f32),
        ]
    }
}

fn has_area(rect: Rect) -> bool {
    rect.width > 0.0 && rect.height > 0.0 && valid_rect(rect)
}
