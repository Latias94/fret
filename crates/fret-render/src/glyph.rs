//! Shared mask metadata and monochrome glyph presentation.

use crate::{Color, ColorTransfer};

/// Default display transfer for grayscale glyph coverage.
pub const DEFAULT_GLYPH_DISPLAY_TRANSFER: ColorTransfer = ColorTransfer::Srgb;

/// The low two bits of the final glyph instance word select the mask channels.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlyphMaskKind {
    /// Grayscale text coverage eligible for display calibration.
    MonochromeText = 0,
    /// A bitmap with color and alpha supplied by the glyph raster.
    ColorBitmap = 1,
    /// Linear coverage for a vector icon.
    LinearIcon = 2,
    /// A color glyph's alpha used as a silhouette for the run tint.
    ColorTintMask = 3,
}

/// Mask kind, sampling flag and calibration strength in one glyph instance word.
#[derive(Debug, Clone, Copy)]
pub struct GlyphMaskMeta(u32);

impl GlyphMaskMeta {
    const KIND_MASK: u32 = 3;
    const EXACT_TEXEL: u32 = 1 << 2;
    const STRENGTH_SHIFT: u32 = 8;
    const STRENGTH_MASK: u32 = 255;

    /// Packs sampling metadata. Monochrome calibration strength tapers from 18 to 36 ppem.
    pub fn new(kind: GlyphMaskKind, size_px_q4: u16, exact_texel: bool) -> Self {
        const FULL: u16 = 18 * 16;
        const END: u16 = 36 * 16;
        let mut bits = kind as u32;
        if kind == GlyphMaskKind::MonochromeText {
            // Keep full stem calibration up to 18 ppem and taper it out by 36 ppem.
            // The display transfer still applies at every size.
            let range = u32::from(END - FULL);
            let remaining = u32::from(END - size_px_q4.clamp(FULL, END));
            let strength = (remaining * Self::STRENGTH_MASK + range / 2) / range;
            bits |= strength << Self::STRENGTH_SHIFT;
            bits |= u32::from(exact_texel) * Self::EXACT_TEXEL;
        }
        Self(bits)
    }

    /// Returns the packed word used by the glyph shader.
    pub fn bits(self) -> u32 {
        self.0
    }

    /// Returns the mask's sampling mode.
    pub fn kind(self) -> GlyphMaskKind {
        match self.0 & Self::KIND_MASK {
            0 => GlyphMaskKind::MonochromeText,
            1 => GlyphMaskKind::ColorBitmap,
            2 => GlyphMaskKind::LinearIcon,
            _ => GlyphMaskKind::ColorTintMask,
        }
    }

    /// Reports whether monochrome coverage can be loaded at exact texel centers.
    pub fn exact_texel(self) -> bool {
        self.0 & Self::EXACT_TEXEL != 0
    }

    /// Returns the monochrome calibration weight from zero to one.
    pub fn strength(self) -> f32 {
        glyph_strength(self.0)
    }
}

/// DirectWrite-derived GPUI calibration coefficients. `Default` is neutral.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GammaParams {
    /// Display gamma used to choose the calibration coefficients.
    pub gamma: f32,
    /// Non-negative contrast boost for dark text.
    pub contrast: f32,
    /// Bias slope, bias intercept, gain slope, and gain intercept, in that order.
    pub gamma_ratios: [f32; 4],
}

impl Default for GammaParams {
    fn default() -> Self {
        Self {
            gamma: 1.0,
            contrast: 0.0,
            gamma_ratios: [0.0; 4],
        }
    }
}

impl GammaParams {
    /// Selects GPUI's gamma coefficients at the nearest tenth in `1.0..=2.2`.
    /// Non-finite inputs use neutral values and contrast is floored at zero.
    pub fn from_gamma_and_contrast(gamma: f32, contrast: f32) -> Self {
        const RATIOS: [[f32; 4]; 13] = [
            [0.0000, 0.0000, 0.0000, 0.0000],
            [0.0166, -0.0807, 0.2227, -0.0751],
            [0.0350, -0.1760, 0.4325, -0.1370],
            [0.0543, -0.2821, 0.6302, -0.1876],
            [0.0739, -0.3963, 0.8167, -0.2287],
            [0.0933, -0.5161, 0.9926, -0.2616],
            [0.1121, -0.6395, 1.1588, -0.2877],
            [0.1300, -0.7649, 1.3159, -0.3080],
            [0.1469, -0.8911, 1.4644, -0.3234],
            [0.1627, -1.0170, 1.6051, -0.3347],
            [0.1773, -1.1420, 1.7385, -0.3426],
            [0.1908, -1.2652, 1.8650, -0.3476],
            [0.2031, -1.3864, 1.9851, -0.3501],
        ];
        const NORM_13: f32 = 65_536.0 / (255.0 * 255.0);
        const NORM_24: f32 = 256.0 / 255.0;
        let gamma = if gamma.is_finite() {
            gamma.clamp(1.0, 2.2)
        } else {
            1.0
        };
        let contrast = if contrast.is_finite() {
            contrast.max(0.0)
        } else {
            0.0
        };
        let index = (gamma * 10.0).round() as usize - 10;
        let [bias_slope, bias, gain_slope, gain] = RATIOS[index];
        Self {
            gamma,
            contrast,
            gamma_ratios: [
                bias_slope * NORM_13,
                bias * NORM_24,
                gain_slope * NORM_13,
                gain * NORM_24,
            ],
        }
    }

    /// Shared defaults for native display, offscreen capture and software rendering.
    pub fn platform_default() -> Self {
        if cfg!(target_os = "windows") {
            Self::from_gamma_and_contrast(1.8, 0.5)
        } else if cfg!(any(target_os = "macos", target_os = "linux")) {
            Self::from_gamma_and_contrast(1.8, 1.0)
        } else {
            Self::default()
        }
    }

    /// Reports whether the calibration parameters are finite and in range.
    pub fn is_valid(self) -> bool {
        self.gamma.is_finite()
            && self.gamma > 0.0
            && self.contrast.is_finite()
            && self.contrast >= 0.0
            && self.gamma_ratios.into_iter().all(f32::is_finite)
    }

    /// Reports whether contrast or gamma coefficients enable calibration.
    pub fn is_tuned(self) -> bool {
        self.gamma_ratios != [0.0; 4] || self.contrast != 0.0
    }
}

/// Ink-dependent terms shared by all glyphs in a run.
#[derive(Debug, Clone, Copy)]
pub struct GlyphCoverage {
    correction: Option<[f32; 3]>,
    display_lightness: Option<f32>,
}

impl GlyphCoverage {
    /// Precomputes coverage correction for a straight linear run color and display transfer.
    pub fn new(color: Color, gamma: GammaParams, transfer: ColorTransfer) -> Self {
        let [r, g, b, _] = color.to_array();
        let correction = gamma.is_tuned().then(|| {
            let brightness = glyph_brightness(r, g, b);
            let [a, b, c, d] = gamma.gamma_ratios;
            [
                glyph_contrast(brightness, gamma.contrast),
                a * brightness + b,
                c * brightness + d,
            ]
        });
        Self {
            correction,
            display_lightness: (transfer == ColorTransfer::Srgb)
                .then(|| glyph_display_lightness(r, g, b)),
        }
    }

    /// Applies stem calibration at the given strength, followed by display transfer correction.
    pub fn apply(self, mask: f32, strength: f32) -> f32 {
        if mask == 0.0 || mask == 1.0 {
            return mask;
        }
        let coverage = match self.correction {
            Some([contrast, bias, gain]) if strength > 0.0 => {
                glyph_calibrate(mask, contrast, bias, gain, strength)
            }
            _ => mask,
        };
        self.display_lightness.map_or(coverage, |lightness| {
            glyph_display_coverage(coverage, lightness)
        })
    }
}

// Emit the scalar expressions as Rust and WGSL. Keep backend code limited to
// sampling the mask and supplying the run color, instance word and pass policy.
macro_rules! glyph_math {
    ($(fn $name:ident($($arg:ident : $ty:ident),*) -> f32 {
        $(let $local:ident = $expr:expr;)*
        $result:expr
    })*) => {
        $(fn $name($($arg: $ty),*) -> f32 {
            $(let $local = $expr;)*
            $result
        })*

        #[doc(hidden)]
        pub const GLYPH_MATH_WGSL: &str = concat!($(
            "fn ", stringify!($name), "(", $(stringify!($arg : $ty), ",",)* ") -> f32 {\n",
            $("let ", stringify!($local), " = ", stringify!($expr), ";\n",)*
            "return ", stringify!($result), ";\n}\n",
        )*);
    };
}

fn clamp_unit(value: f32) -> f32 {
    value.clamp(0.0, 1.0)
}

fn glyph_encode_srgb(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

fn glyph_decode_srgb(value: f32) -> f32 {
    Color::from_srgb(value, 0.0, 0.0, 1.0).r
}

fn glyph_strength(meta: u32) -> f32 {
    ((meta >> GlyphMaskMeta::STRENGTH_SHIFT) & GlyphMaskMeta::STRENGTH_MASK) as f32 / 255.0
}

glyph_math! {
    fn glyph_brightness(r: f32, g: f32, b: f32) -> f32 {
        0.30 * glyph_encode_srgb(clamp_unit(r))
            + 0.59 * glyph_encode_srgb(clamp_unit(g))
            + 0.11 * glyph_encode_srgb(clamp_unit(b))
    }
    fn glyph_contrast(brightness: f32, contrast: f32) -> f32 {
        contrast * clamp_unit(4.0 * (0.75 - brightness))
    }
    fn glyph_calibrate(mask: f32, contrast: f32, bias: f32, gain: f32, strength: f32) -> f32 {
        let alpha = mask * (contrast + 1.0) / (mask * contrast + 1.0);
        let correction = bias * alpha + gain;
        let calibrated = clamp_unit(alpha + alpha * (1.0 - alpha) * correction);
        mask + (calibrated - mask) * strength
    }
    fn glyph_display_lightness(r: f32, g: f32, b: f32) -> f32 {
        glyph_encode_srgb(clamp_unit(0.2126 * r + 0.7152 * g + 0.0722 * b))
    }
    fn glyph_display_coverage(mask: f32, lightness: f32) -> f32 {
        let dark = 1.0 - glyph_decode_srgb(1.0 - mask);
        dark + (glyph_decode_srgb(mask) - dark) * lightness
    }
}

/// WGSL ABI constants formatted from the Rust bit layout and mask discriminants.
#[doc(hidden)]
pub fn glyph_mask_wgsl() -> String {
    format!(
        "const MONOCHROME_TEXT: u32 = {}u;\n\
         const COLOR_BITMAP: u32 = {}u;\n\
         const LINEAR_ICON: u32 = {}u;\n\
         const COLOR_TINT_MASK: u32 = {}u;\n\
         const GLYPH_KIND_MASK: u32 = {}u;\n\
         const EXACT_TEXEL: u32 = {}u;\n\
         fn glyph_strength(packed_mask: u32) -> f32 {{ return f32((packed_mask >> {}u) & {}u) / {}.0; }}\n",
        GlyphMaskKind::MonochromeText as u8,
        GlyphMaskKind::ColorBitmap as u8,
        GlyphMaskKind::LinearIcon as u8,
        GlyphMaskKind::ColorTintMask as u8,
        GlyphMaskMeta::KIND_MASK,
        GlyphMaskMeta::EXACT_TEXEL,
        GlyphMaskMeta::STRENGTH_SHIFT,
        GlyphMaskMeta::STRENGTH_MASK,
        GlyphMaskMeta::STRENGTH_MASK,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_coverage_keeps_endpoints_and_attenuates_polarity_at_display_sizes() {
        let meta = |ppem: u16| GlyphMaskMeta::new(GlyphMaskKind::MonochromeText, ppem * 16, true);
        let small = meta(12);
        let middle = meta(27);
        let large = meta(36);
        assert_eq!(small.strength(), 1.0);
        assert_eq!(middle.strength(), 128.0 / 255.0);
        assert_eq!(large.strength(), 0.0);
        assert_eq!(small.kind(), GlyphMaskKind::MonochromeText);
        assert!(small.exact_texel() && middle.exact_texel() && large.exact_texel());
        let gamma = GammaParams::from_gamma_and_contrast(1.8, 1.0);
        for color in [
            Color::BLACK,
            Color::WHITE,
            Color::from_srgb8(255, 255, 0, 255),
        ] {
            let tuned = GlyphCoverage::new(color, gamma, ColorTransfer::Srgb);
            let neutral = GlyphCoverage::new(color, GammaParams::default(), ColorTransfer::Srgb);
            let coverage = |metadata: GlyphMaskMeta| tuned.apply(0.5, metadata.strength());
            let full = coverage(small);
            let mid = coverage(middle);
            let none = coverage(large);
            assert_eq!(none, neutral.apply(0.5, 1.0));
            assert!(full.min(none) < mid && mid < full.max(none), "{color:?}");
            assert_eq!(tuned.apply(0.0, small.strength()), 0.0);
            assert_eq!(tuned.apply(1.0, small.strength()), 1.0);
        }
    }

    #[test]
    fn glyph_gamma_matches_the_gpui_table_and_rounds_to_tenths() {
        let tuning = GammaParams::from_gamma_and_contrast;
        let tuned = tuning(1.8, 0.5);
        let expected_ratios = [0.148_054_42, -0.894_594_5, 1.475_908, -0.324_668_23];
        for (actual, expected) in tuned.gamma_ratios.into_iter().zip(expected_ratios) {
            assert!((actual - expected).abs() < 1e-6);
        }
        assert_eq!(tuned.gamma, 1.8);
        assert_eq!(tuned.contrast, 0.5);
        assert_eq!(tuning(1.84, 0.5).gamma_ratios, tuned.gamma_ratios);
        assert_eq!(
            tuning(1.86, 0.5).gamma_ratios,
            tuning(1.9, 0.5).gamma_ratios
        );
        assert_eq!(tuning(0.5, 0.0), GammaParams::default());
        assert_eq!(tuning(8.0, 1.0), tuning(2.2, 1.0));
    }

    #[test]
    fn glyph_gamma_uses_neutral_invalid_components_and_calibrates_desktop_defaults() {
        for (gamma, contrast) in [
            (0.0, 0.0),
            (-1.0, 0.0),
            (f32::NAN, 0.0),
            (1.0, f32::INFINITY),
        ] {
            assert_eq!(
                GammaParams::from_gamma_and_contrast(gamma, contrast),
                GammaParams::default()
            );
        }
        assert_eq!(
            GammaParams::from_gamma_and_contrast(1.0, -0.5),
            GammaParams::default()
        );
        let identity = GammaParams::default();
        assert_eq!(
            (identity.gamma, identity.contrast, identity.gamma_ratios),
            (1.0, 0.0, [0.0; 4])
        );
        let platform = GammaParams::platform_default();
        #[cfg(target_os = "windows")]
        assert_eq!((platform.gamma, platform.contrast), (1.8, 0.5));
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert_eq!((platform.gamma, platform.contrast), (1.8, 1.0));
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        assert_eq!(platform, identity);
    }
}
