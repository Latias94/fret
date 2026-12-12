use std::sync::OnceLock;

use fret_render::{
    BgImagePaint, Color, GpuBgImagePayload, Rect, TextureFit, TexturePaint, TextureSampling,
    UvRect, map_bg_image_local_to_uv, map_sprite_local_to_uv,
};

use crate::CpuRenderError;
use crate::pixel::{Pixel, lerp, linear_to_srgb, premultiply, quantize, srgb_to_linear, unit};

static SRGB_DECODING: OnceLock<[f32; 256]> = OnceLock::new();

/// How texels contribute to a sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CpuTextureFilter {
    /// Selects the nearest texel.
    Nearest,
    /// Interpolates the four surrounding texels in linear light.
    #[default]
    Linear,
}

/// How one texture axis is sampled beyond the unit interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CpuTextureAddress {
    /// Extends the edge texel beyond each boundary.
    #[default]
    ClampToEdge,
    /// Wraps coordinates to repeat the texture.
    Repeat,
    /// Alternates forward and reflected copies of the texture.
    MirrorRepeat,
}

/// Software texture sampling options. Defaults to linear filtering and clamped edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpuSampler {
    /// Texel filter used for each sample.
    pub filter: CpuTextureFilter,
    /// Addressing modes for the U and V axes, respectively.
    pub address: [CpuTextureAddress; 2],
}

/// A CPU texture registered by the caller, sampled in linear light.
#[derive(Debug)]
pub struct CpuTexture {
    size: [u32; 2],
    // Like the GPU's static sprite upload, store sRGB-encoded linear premultiplied RGB.
    texels: Vec<[u8; 4]>,
    sampler: CpuSampler,
}

impl CpuTexture {
    /// Uploads tightly packed straight sRGB RGBA8 texels in top-to-bottom row order.
    pub fn from_rgba8(width: u32, height: u32, bytes: &[u8]) -> Result<Self, CpuRenderError> {
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|len| len.checked_mul(4));
        if width == 0 || height == 0 || len != Some(bytes.len()) {
            return Err(CpuRenderError::InvalidTexture);
        }
        let decode = decoding();
        let texels = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[r, g, b, a]| {
                let encode = |s: u8| {
                    if a == 255 {
                        s
                    } else {
                        quantize(linear_to_srgb(decode[s as usize] * (f32::from(a) / 255.0)))
                    }
                };
                [encode(r), encode(g), encode(b), a]
            })
            .collect();
        Ok(Self {
            size: [width, height],
            texels,
            sampler: CpuSampler::default(),
        })
    }

    /// Selects the sampler used when drawing this texture.
    #[must_use]
    pub fn with_sampler(mut self, sampler: CpuSampler) -> Self {
        self.sampler = sampler;
        self
    }

    /// Returns the width and height in texels.
    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    fn sample(&self, uv: [f32; 2], sampler: CpuSampler) -> Pixel {
        let coords = std::array::from_fn(|axis| {
            let value = uv[axis];
            let value = match sampler.address[axis] {
                CpuTextureAddress::ClampToEdge => value.clamp(0.0, 1.0),
                CpuTextureAddress::Repeat => value.rem_euclid(1.0),
                CpuTextureAddress::MirrorRepeat => 1.0 - (value.rem_euclid(2.0) - 1.0).abs(),
            };
            value * self.size[axis] as f32
        });
        let decode = decoding();
        let texel = |coords: [i64; 2]| {
            let [x, y] = std::array::from_fn(|axis| {
                let extent = i64::from(self.size[axis]);
                (match sampler.address[axis] {
                    CpuTextureAddress::Repeat => coords[axis].rem_euclid(extent),
                    _ => coords[axis].clamp(0, extent - 1),
                }) as usize
            });
            let [r, g, b, a] = self.texels[y * self.size[0] as usize + x];
            [
                decode[r as usize],
                decode[g as usize],
                decode[b as usize],
                f32::from(a) / 255.0,
            ]
        };
        if sampler.filter == CpuTextureFilter::Nearest {
            return texel(coords.map(|value| value.floor() as i64));
        }
        let [x, y] = coords.map(|value| value - 0.5);
        let (left, top) = (x.floor() as i64, y.floor() as i64);
        let (dx, dy) = (x - left as f32, y - top as f32);
        let row = |y| lerp(texel([left, y]), texel([left + 1, y]), dx);
        lerp(row(top), row(top + 1), dy)
    }
}

fn decoding() -> &'static [f32; 256] {
    SRGB_DECODING.get_or_init(|| std::array::from_fn(|i| srgb_to_linear(i as f32 / 255.0)))
}

pub(crate) struct Sprite<'a> {
    pub texture: &'a CpuTexture,
    pub bounds: Rect,
    pub uv: UvRect,
    pub tint: Color,
    pub paint: TexturePaint,
    pub fit: TextureFit,
    pub external: bool,
}

impl Sprite<'_> {
    pub(crate) fn sample(&self, point: [f32; 2]) -> Pixel {
        let size = self.texture.size().map(|value| value as f32);
        // An external view uses the supplied UVs without the sprite atlas's half-texel inset.
        let uv = if self.external {
            let [x, y] = point;
            let [u, v] = [
                (x - self.bounds.x) / self.bounds.width,
                (y - self.bounds.y) / self.bounds.height,
            ];
            [
                self.uv.u0 + u * (self.uv.u1 - self.uv.u0),
                self.uv.v0 + v * (self.uv.v1 - self.uv.v0),
            ]
        } else {
            let Some(uv) = map_sprite_local_to_uv(
                point,
                self.bounds,
                self.uv,
                self.fit,
                size,
                self.paint,
                false,
            ) else {
                return [0.0; 4];
            };
            uv
        };
        if !uv.into_iter().all(f32::is_finite) {
            return [0.0; 4];
        }
        let mut sampler = self.texture.sampler;
        let uv = if self.paint.sampling == TextureSampling::Nearest {
            sampler.filter = CpuTextureFilter::Nearest;
            let edges = [[self.uv.u0, self.uv.u1], [self.uv.v0, self.uv.v1]];
            std::array::from_fn(|axis| {
                let [a, b] = edges[axis];
                let (lo, hi) = (a.min(b), a.max(b));
                let size = size[axis];
                // Clamp partial atlas axes to their occupied texels. Full and tiled axes
                // retain the address mode of the registered sampler.
                if lo >= 0.0 && hi <= 1.0 && hi - lo < 1.0 {
                    let first = (lo * size).floor();
                    let last = ((hi * size).ceil() - 1.0).max(first);
                    let range = |texel: f32| (texel.clamp(0.0, size - 1.0) + 0.5) / size;
                    uv[axis].clamp(range(first), range(last))
                } else {
                    uv[axis]
                }
            })
        } else {
            uv
        };
        let texel = self.texture.sample(uv, sampler);
        let tint = premultiply(self.tint);
        std::array::from_fn(|i| texel[i] * tint[i])
    }

    pub(crate) fn sample_bg_image(
        &self,
        point: [f32; 2],
        payload: &GpuBgImagePayload,
        paint: BgImagePaint,
    ) -> Pixel {
        let size = self.texture.size().map(|value| value as f32);
        let Some(uv) = map_bg_image_local_to_uv(point, self.bounds, size, payload, paint.rtl)
        else {
            return [0.0; 4];
        };
        let filter = if payload.modes_packed.to_le_bytes()[2] == 1 {
            CpuTextureFilter::Nearest
        } else {
            CpuTextureFilter::Linear
        };
        let texel = self.texture.sample(
            uv,
            CpuSampler {
                filter,
                address: [CpuTextureAddress::ClampToEdge; 2],
            },
        );
        let opacity = unit(paint.opacity);
        std::array::from_fn(|i| texel[i] * payload.tint_rgba[i] * opacity)
    }
}
