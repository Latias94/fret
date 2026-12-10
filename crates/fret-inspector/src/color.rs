//! HDR color state and an adapter for caller-authored `.fret` skins.

mod skin;
mod space;

pub use skin::{
    ColorEdit, ColorEditKind, ColorPickerController, ColorPickerEvent, ColorPickerParts,
    ColorSkinError, EyedropperRequest,
};

use fret_render::Color;
use space::{decode_srgb, encode_srgb, from_hsv, from_okhsl, to_hsv, to_okhsl};

/// Suggested limits for graphical exposure controls. Numeric entry can exceed them.
pub const EV_SOFT_RANGE: [f64; 2] = [-8.0, 8.0];
pub const EV_STEP: f64 = 0.1;
const RECENT_LIMIT: usize = 16;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColorPlane {
    #[default]
    Sv,
    Okhsl,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColorReadout {
    #[default]
    Linear,
    Srgb,
    Hex,
}

/// The active plane's third coordinate is HSV value or OKHSL lightness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorNumber {
    Hue,
    Saturation,
    Tone,
    Red,
    Green,
    Blue,
    Alpha,
    Exposure,
}

/// The normalized base in linear sRGB and its binary exposure in stops.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Exposure {
    base_rgb: [f64; 3],
    ev: f64,
}

impl Exposure {
    pub fn base_rgb(self) -> [f64; 3] {
        self.base_rgb
    }

    pub fn ev(self) -> f64 {
        self.ev
    }

    pub fn intensity(self) -> f64 {
        self.ev.exp2()
    }

    /// Reconstructs the linear RGB channels at `f32` precision.
    pub fn linear_rgb(self) -> [f32; 3] {
        self.base_rgb
            .map(|channel| (channel * self.intensity()) as f32)
    }
}

/// A value the color picker cannot represent or parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ColorValueError {
    /// The input color has invalid linear channels or alpha.
    #[error("color requires finite nonnegative RGB and alpha between 0 and 1")]
    InvalidColor,
    /// A numeric edit is nonfinite or cannot be parsed.
    #[error("expected a finite numeric color value")]
    InvalidNumber,
    /// A hex edit is outside the accepted sRGB notation.
    #[error("expected an sRGB hex color")]
    InvalidHex,
    /// Scaling the base channels would produce an unrepresentable linear color.
    #[error("exposure exceeds the representable linear color range")]
    InvalidExposure,
}

#[derive(Debug, Clone, Copy)]
struct WorkingColor {
    linear: Color,
    exposure: Exposure,
    hints: [[f64; 2]; 2],
}

impl WorkingColor {
    fn import(linear: Color, minimum_ev: f64, hints: [[f64; 2]; 2]) -> Self {
        let rgb = rgb(linear);
        let peak = rgb.into_iter().fold(0.0, f64::max);
        let ev = minimum_ev.max(peak.log2());
        let base_rgb = rgb.map(|channel| (channel / ev.exp2()).min(1.0));
        Self {
            linear,
            exposure: Exposure { base_rgb, ev },
            hints,
        }
    }

    fn coordinates(self, plane: ColorPlane) -> [f64; 3] {
        let base = self.exposure.base_rgb;
        match plane {
            ColorPlane::Sv => to_hsv(base, self.hints[0]),
            ColorPlane::Okhsl => to_okhsl(base, self.hints[1]),
        }
    }

    fn apply_exposure(&mut self, exposure: Exposure) -> Result<(), ColorValueError> {
        let intensity = exposure.intensity();
        let [r, g, b] = exposure.linear_rgb();
        if !(intensity > 0.0 && intensity.is_finite()) || ![r, g, b].into_iter().all(f32::is_finite)
        {
            return Err(ColorValueError::InvalidExposure);
        }
        self.exposure = exposure;
        self.linear = Color::from_linear(r, g, b, self.linear.a);
        Ok(())
    }
}

/// The picker's editable color and palette. The linear value is preserved across display changes.
#[derive(Debug)]
pub struct ColorPicker {
    working: WorkingColor,
    plane: ColorPlane,
    readout: ColorReadout,
    saved: Vec<Color>,
    recent: Vec<Color>,
}

impl ColorPicker {
    pub fn new(linear: Color) -> Result<Self, ColorValueError> {
        validate_color(linear)?;
        Ok(Self {
            working: WorkingColor::import(linear, 0.0, [[0.0; 2]; 2]),
            plane: ColorPlane::default(),
            readout: ColorReadout::default(),
            saved: Vec::new(),
            recent: Vec::new(),
        })
    }

    /// Imports another committed value and derives its initial exposure. The UI preferences
    /// and palettes survive binding to a different value.
    pub fn replace_color(&mut self, linear: Color) -> Result<(), ColorValueError> {
        validate_color(linear)?;
        self.working = WorkingColor::import(linear, 0.0, [[0.0; 2]; 2]);
        Ok(())
    }

    pub fn linear(&self) -> Color {
        self.working.linear
    }

    pub fn exposure(&self) -> Exposure {
        self.working.exposure
    }

    pub fn plane(&self) -> ColorPlane {
        self.plane
    }

    pub fn set_plane(&mut self, plane: ColorPlane) {
        self.plane = plane;
    }

    pub fn readout(&self) -> ColorReadout {
        self.readout
    }

    pub fn set_readout(&mut self, readout: ColorReadout) {
        self.readout = readout;
    }

    /// Hue in degrees and the active plane's saturation and value or lightness in `0..=1`.
    pub fn coordinates(&self) -> [f64; 3] {
        self.working.coordinates(self.plane)
    }

    pub fn set_plane_point(&mut self, saturation: f64, tone: f64) -> Result<(), ColorValueError> {
        self.set_coordinates([self.coordinates()[0], saturation, tone])
    }

    /// Applies a plane point and hue while preserving exposure and alpha.
    pub fn set_coordinates(&mut self, coordinates: [f64; 3]) -> Result<(), ColorValueError> {
        if !coordinates.into_iter().all(f64::is_finite) {
            return Err(ColorValueError::InvalidNumber);
        }
        let [h, s, tone] = coordinates;
        let coordinates = [h.clamp(0.0, 360.0), s.clamp(0.0, 1.0), tone.clamp(0.0, 1.0)];
        if coordinates == self.coordinates() {
            return Ok(());
        }
        let (hint, base_rgb) = match self.plane {
            ColorPlane::Sv => (0, from_hsv(coordinates)),
            ColorPlane::Okhsl => (1, from_okhsl(coordinates)),
        };
        self.working.apply_exposure(Exposure {
            base_rgb,
            ..self.exposure()
        })?;
        self.working.hints[hint] = [coordinates[0], coordinates[1]];
        Ok(())
    }

    /// Linear and sRGB numeric readouts represent the full HDR channels. The sRGB transfer
    /// function extends above 1. Alpha is linear in both readouts.
    pub fn rgb_readout(&self) -> [f64; 3] {
        let rgb = rgb(self.linear());
        if self.readout == ColorReadout::Srgb {
            rgb.map(encode_srgb)
        } else {
            rgb
        }
    }

    pub fn number(&self, field: ColorNumber) -> f64 {
        match field {
            ColorNumber::Hue => self.coordinates()[0],
            ColorNumber::Saturation => self.coordinates()[1],
            ColorNumber::Tone => self.coordinates()[2],
            ColorNumber::Red => self.rgb_readout()[0],
            ColorNumber::Green => self.rgb_readout()[1],
            ColorNumber::Blue => self.rgb_readout()[2],
            ColorNumber::Alpha => self.linear().a.into(),
            ColorNumber::Exposure => self.exposure().ev(),
        }
    }

    pub fn set_number(&mut self, field: ColorNumber, value: f64) -> Result<(), ColorValueError> {
        if !value.is_finite() {
            return Err(ColorValueError::InvalidNumber);
        }
        match field {
            ColorNumber::Hue | ColorNumber::Saturation | ColorNumber::Tone => {
                let [h, s, tone] = self.coordinates();
                let coordinates = match field {
                    ColorNumber::Hue => [value, s, tone],
                    ColorNumber::Saturation => [h, value, tone],
                    _ => [h, s, value],
                };
                self.set_coordinates(coordinates)
            }
            ColorNumber::Alpha => {
                self.working.linear.a = value.clamp(0.0, 1.0) as f32;
                Ok(())
            }
            ColorNumber::Exposure => self.working.apply_exposure(Exposure {
                ev: value,
                ..self.exposure()
            }),
            ColorNumber::Red | ColorNumber::Green | ColorNumber::Blue => {
                let mut color = self.linear();
                let channel = match field {
                    ColorNumber::Red => &mut color.r,
                    ColorNumber::Green => &mut color.g,
                    _ => &mut color.b,
                };
                let value = value.max(0.0);
                *channel = if self.readout == ColorReadout::Srgb {
                    decode_srgb(value)
                } else {
                    value
                } as f32;
                validate_color(color)?;
                if color != self.linear() {
                    self.working =
                        WorkingColor::import(color, self.exposure().ev(), self.working.hints);
                }
                Ok(())
            }
        }
    }

    pub fn hex_preview(&self) -> String {
        format_hex(self.linear())
    }

    pub fn hex_is_sdr_preview(&self) -> bool {
        rgb(self.linear()).into_iter().any(|channel| channel > 1.0)
    }

    /// A changed hex submission replaces RGB with an SDR value. Six- and three-digit forms
    /// preserve alpha. Re-entering the displayed preview preserves the original HDR value.
    pub fn commit_hex(&mut self, text: &str) -> Result<(), ColorValueError> {
        self.apply_hex(text).map(|_| ())
    }

    fn apply_hex(&mut self, text: &str) -> Result<HexChannels, ColorValueError> {
        let text = text.trim();
        let mut color = Color::from_hex(text).ok_or(ColorValueError::InvalidHex)?;
        let channels = if matches!(text.len(), 4 | 7) {
            color.a = self.linear().a;
            HexChannels::Rgb
        } else {
            HexChannels::Rgba
        };
        if format_hex(color) != self.hex_preview() {
            self.working = WorkingColor::import(color, 0.0, self.working.hints);
        }
        Ok(channels)
    }

    /// Replaces the saved palette atomically, preserving the caller's order.
    pub fn set_saved_swatches(
        &mut self,
        colors: impl IntoIterator<Item = Color>,
    ) -> Result<(), ColorValueError> {
        let mut saved = Vec::new();
        for color in colors {
            validate_color(color)?;
            if !saved.contains(&color) {
                saved.push(color);
            }
        }
        self.saved = saved;
        Ok(())
    }

    pub fn saved_swatches(&self) -> &[Color] {
        &self.saved
    }

    pub fn recent_swatches(&self) -> &[Color] {
        &self.recent
    }

    pub fn save_current(&mut self) {
        let color = self.linear();
        if !self.saved.contains(&color) {
            self.saved.push(color);
        }
    }

    /// Records a committed color. Recent swatches are deduplicated and bounded.
    pub fn remember_current(&mut self) {
        self.remember(self.linear());
    }

    fn remember(&mut self, color: Color) {
        self.recent.retain(|previous| *previous != color);
        self.recent.insert(0, color);
        self.recent.truncate(RECENT_LIMIT);
    }
}

enum HexChannels {
    Rgb,
    Rgba,
}

fn rgb(color: Color) -> [f64; 3] {
    [color.r, color.g, color.b].map(f64::from)
}

fn validate_color(color: Color) -> Result<(), ColorValueError> {
    if rgb(color)
        .into_iter()
        .all(|channel| channel.is_finite() && channel >= 0.0)
        && (0.0..=1.0).contains(&color.a)
    {
        Ok(())
    } else {
        Err(ColorValueError::InvalidColor)
    }
}

fn format_hex(color: Color) -> String {
    let [r, g, b] = rgb(color).map(|channel| to_byte(encode_srgb(channel.min(1.0))));
    let a = to_byte(color.a.into());
    if a == 255 {
        format!("#{r:02X}{g:02X}{b:02X}")
    } else {
        format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    }
}

fn to_byte(value: f64) -> u8 {
    (value * 255.0).round() as u8
}
