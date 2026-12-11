//! Embedded bitmap strikes in sRGB or linear coverage.

#[cfg(feature = "raster-png")]
use std::io::Cursor;

use skrifa::{
    FontRef, GlyphId, MetadataProvider,
    bitmap::{BitmapData, BitmapFormat, BitmapGlyph, BitmapStrikes, MaskData, Origin},
    instance::Size,
    raw::TableProvider,
    string::StringId,
};

use super::{MAX_RASTER_EXTENT, RasterContent, RasterImage, RasterPlacement, image::encode_color};

const MAX_SOURCE_EXTENT: u32 = 4096;

pub(super) fn color_strikes<'a>(
    font: &FontRef<'a>,
    size: Size,
    glyph: GlyphId,
) -> impl Iterator<Item = BitmapGlyph<'a>> {
    strikes(font, size, glyph, [BitmapFormat::Sbix, BitmapFormat::Cbdt])
        .filter(|strike| matches!(strike.data, BitmapData::Png(_) | BitmapData::Bgra(_)))
}

pub(super) fn alpha_strikes<'a>(
    font: &FontRef<'a>,
    size: Size,
    glyph: GlyphId,
) -> impl Iterator<Item = BitmapGlyph<'a>> {
    strikes(font, size, glyph, [BitmapFormat::Ebdt, BitmapFormat::Cbdt])
        .filter(|strike| matches!(strike.data, BitmapData::Mask(_)))
}

fn strikes<'a>(
    font: &FontRef<'a>,
    size: Size,
    glyph: GlyphId,
    formats: [BitmapFormat; 2],
) -> impl Iterator<Item = BitmapGlyph<'a>> {
    let font = font.clone();
    formats.into_iter().filter_map(move |format| {
        BitmapStrikes::with_format(&font, format)?
            .glyph_for_size(size, glyph)
            .filter(|strike| strike.ppem_x > 0.0 && strike.ppem_y > 0.0)
    })
}

#[derive(Default)]
pub(super) struct Decoder {
    decoded: Vec<u8>,
    intermediate: Vec<u8>,
}

impl Decoder {
    pub(super) fn render(
        &mut self,
        font: &FontRef<'_>,
        strike: &BitmapGlyph<'_>,
        size: f32,
        image: &mut RasterImage,
    ) -> Option<()> {
        let scale = [size / strike.ppem_x, size / strike.ppem_y];
        let (source, content) = self.decode(strike)?;
        let target = std::array::from_fn(|axis| (source[axis] as f32 * scale[axis]) as u32);
        if !valid_size(target, MAX_RASTER_EXTENT) {
            return None;
        }
        let [left, top] = bearings(font, strike, source[1], scale);
        image.clear();
        image.content = content;
        let [width, height] = target;
        image.placement = RasterPlacement {
            left,
            top,
            width,
            height,
        };
        if target == source {
            image.data.extend_from_slice(&self.decoded);
        } else if content == RasterContent::Color {
            self.resize::<4>(source, target, &mut image.data);
        } else {
            self.resize::<1>(source, target, &mut image.data);
        }
        if content == RasterContent::Color {
            for pixel in image.data.as_chunks_mut::<4>().0 {
                *pixel = encode_color(pixel.map(|channel| f32::from(channel) / 255.0));
            }
        }
        Some(())
    }

    fn decode(&mut self, strike: &BitmapGlyph<'_>) -> Option<([u32; 2], RasterContent)> {
        let [width, height] = [strike.width, strike.height];
        self.decoded.clear();
        if let BitmapData::Png(bytes) = strike.data {
            return decode_png(bytes, &mut self.decoded).map(|size| (size, RasterContent::Color));
        }
        if !valid_size([width, height], MAX_SOURCE_EXTENT) {
            return None;
        }
        let pixels = width as usize * height as usize;
        let content = match &strike.data {
            BitmapData::Bgra(bytes) => {
                // OpenType stores premultiplied BGRA. Resize all strikes in the same straight RGBA format.
                for &[b, g, r, a] in bytes.get(..pixels * 4)?.as_chunks::<4>().0 {
                    let straight = |v| {
                        ((u32::from(v) * 255 + u32::from(a) / 2) / u32::from(a.max(1))).min(255)
                            as u8
                    };
                    self.decoded.extend(if a == 0 {
                        [0; 4]
                    } else {
                        [straight(r), straight(g), straight(b), a]
                    });
                }
                RasterContent::Color
            }
            BitmapData::Mask(mask) => {
                let row_bits = width as usize * usize::from(mask.bpp);
                let bytes = if mask.is_packed {
                    (row_bits * height as usize).div_ceil(8)
                } else {
                    row_bits.div_ceil(8) * height as usize
                };
                let mask = MaskData {
                    data: mask.data.get(..bytes)?,
                    ..mask.clone()
                };
                self.decoded.resize(pixels, 0);
                mask.decode_to_slice(width, height, &mut self.decoded)
                    .ok()?;
                RasterContent::Mask
            }
            BitmapData::Png(_) => return None,
        };
        Some(([width, height], content))
    }

    fn resize<const N: usize>(
        &mut self,
        [sw, sh]: [u32; 2],
        [dw, dh]: [u32; 2],
        output: &mut Vec<u8>,
    ) {
        resize_axis::<N>(
            &self.decoded,
            [sw as usize, sh as usize],
            dw as usize,
            &mut self.intermediate,
        );
        resize_axis::<N>(
            &self.intermediate,
            [sh as usize, dw as usize],
            dh as usize,
            output,
        );
    }
}

fn valid_size(size: [u32; 2], limit: u32) -> bool {
    size.into_iter().all(|extent| (1..=limit).contains(&extent))
}

#[cfg(feature = "raster-png")]
fn decode_png(bytes: &[u8], out: &mut Vec<u8>) -> Option<[u32; 2]> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    decoder.set_limits(png::Limits {
        bytes: 32 * 1024 * 1024,
    });
    let header = decoder.read_header_info().ok()?;
    let size = [header.width, header.height];
    if !valid_size(size, MAX_SOURCE_EXTENT) {
        return None;
    }
    let mut reader = decoder.read_info().ok()?;
    out.resize(reader.output_buffer_size()?, 0);
    let frame = reader.next_frame(out).ok()?;
    if size != [frame.width, frame.height] {
        return None;
    }
    out.truncate(frame.buffer_size());
    match frame.color_type {
        png::ColorType::Rgba => {}
        png::ColorType::GrayscaleAlpha => {
            let pixels = out.len() / 2;
            out.resize(pixels * 4, 0);
            for i in (0..pixels).rev() {
                let [grey, alpha] = [out[2 * i], out[2 * i + 1]];
                out[i * 4..i * 4 + 4].copy_from_slice(&[grey, grey, grey, alpha]);
            }
        }
        _ => return None,
    }
    Some(size)
}

#[cfg(not(feature = "raster-png"))]
fn decode_png(_bytes: &[u8], _out: &mut Vec<u8>) -> Option<[u32; 2]> {
    None
}

fn bearings(
    font: &FontRef<'_>,
    strike: &BitmapGlyph<'_>,
    height: u32,
    scale: [f32; 2],
) -> [i32; 2] {
    let mut x = strike.inner_bearing_x;
    let mut y = strike.inner_bearing_y;
    if strike.placement_origin == Origin::BottomLeft {
        let units = font.head().ok().map_or(0, |head| head.units_per_em());
        if units != 0 {
            let units = f32::from(units);
            x += strike.bearing_x * strike.ppem_x / units;
            y += strike.bearing_y * strike.ppem_y / units;
            y = corrected_bottom(y, strike.ppem_y / units, || {
                font.localized_strings(StringId::FAMILY_NAME)
                    .any(|name| name.chars().eq("Apple Color Emoji".chars()))
            });
        }
        y += height as f32;
    }
    [(x * scale[0]) as i32, (y * scale[1]) as i32]
}

fn corrected_bottom(
    bottom: f32,
    pixels_per_unit: f32,
    is_apple_emoji: impl FnOnce() -> bool,
) -> f32 {
    if bottom == 0.0 && is_apple_emoji() {
        (-100.0 * pixels_per_unit).round()
    } else {
        bottom
    }
}

// Two separable, alpha-weighted Mitchell passes. Each pass transposes its output
// so the next pass can read across rows, quantizing at the same point on each axis.
fn resize_axis<const N: usize>(
    input: &[u8],
    [width, height]: [usize; 2],
    target: usize,
    out: &mut Vec<u8>,
) {
    const TAPS: usize = 64;
    let ratio = width as f32 / target as f32;
    let radius = 2.0 * ratio.max(1.0);
    let step = ratio.max(1.0).recip();
    let unit = 1.0 / 255.0;
    out.resize(target * height * N, 0);
    for column in 0..target {
        let center = (column as f32 + 0.5) * ratio;
        let left = ((center - radius).floor() as usize).min(width - 1);
        let right = ((center + radius).ceil() as usize).clamp(left + 1, width);
        let trim = (right - left).saturating_sub(TAPS).div_ceil(2);
        let left = left + trim;
        let right = right - trim;
        let mut weights = [0.0; TAPS];
        let weights = &mut weights[..right - left];
        for (i, weight) in weights.iter_mut().enumerate() {
            *weight = mitchell((left as f32 + i as f32 - (center - 0.5)) * step);
        }
        let normalize = weights.iter().sum::<f32>().recip();
        for row in 0..height {
            let base = (row * width + left) * N;
            let dest = (column * height + row) * N;
            let mut sum = [0.0; N];
            let samples = &input[base..base + weights.len() * N];
            for (pixel, &weight) in samples.as_chunks::<N>().0.iter().zip(weights.iter()) {
                let alpha = f32::from(pixel[N - 1]) * unit;
                for i in 0..N - 1 {
                    sum[i] += f32::from(pixel[i]) * unit * weight * alpha;
                }
                sum[N - 1] += alpha * weight;
            }
            let alpha = sum[N - 1];
            let divide = if alpha > 0.0 { alpha.recip() } else { 0.0 };
            for i in 0..N - 1 {
                out[dest + i] = (sum[i] * divide * 255.0) as u8;
            }
            out[dest + N - 1] = (alpha * normalize * 255.0) as u8;
        }
    }
}

fn mitchell(distance: f32) -> f32 {
    let x = distance.abs();
    if x < 1.0 {
        (16.0 + x * x * (21.0 * x - 36.0)) / 18.0
    } else if x < 2.0 {
        // Nonnegative lobes keep small, high-contrast strikes from ringing.
        ((32.0 + x * (-60.0 + x * (36.0 - 7.0 * x))) / 18.0).abs()
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_emoji_missing_descent_uses_the_font_unit_correction() {
        assert_eq!(corrected_bottom(0.0, 109.0 / 1000.0, || true), -11.0);
        assert_eq!(corrected_bottom(0.0, 109.0 / 1000.0, || false), 0.0);
        assert_eq!(
            corrected_bottom(-27.0, 109.0 / 1000.0, || panic!("known descent")),
            -27.0
        );
    }

    #[test]
    fn bgra_strike_converts_premultiplied_color_and_clears_hidden_channels() {
        let strike = BitmapGlyph {
            data: BitmapData::Bgra(&[0, 0, 128, 128, 5, 11, 47, 0]),
            bearing_x: 0.0,
            bearing_y: 0.0,
            inner_bearing_x: 0.0,
            inner_bearing_y: 0.0,
            ppem_x: 64.0,
            ppem_y: 64.0,
            advance: None,
            width: 2,
            height: 1,
            placement_origin: Origin::TopLeft,
        };
        let mut decoder = Decoder::default();
        assert_eq!(
            decoder.decode(&strike),
            Some(([2, 1], RasterContent::Color))
        );
        assert_eq!(decoder.decoded, [255, 0, 0, 128, 0, 0, 0, 0]);
    }

    #[cfg(feature = "raster-png")]
    #[test]
    fn opaque_truecolor_and_grayscale_pngs_expand_to_rgba() {
        for (color, source, expected) in [
            (
                png::ColorType::Rgb,
                &[20, 100, 220][..],
                [20, 100, 220, 255],
            ),
            (png::ColorType::Grayscale, &[91][..], [91, 91, 91, 255]),
            (
                png::ColorType::GrayscaleAlpha,
                &[93, 127][..],
                [93, 93, 93, 127],
            ),
        ] {
            let mut bytes = Vec::new();
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(color);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(source)
                .unwrap();
            let mut decoded = Vec::new();
            assert_eq!(decode_png(&bytes, &mut decoded), Some([1, 1]));
            assert_eq!(decoded, expected);
        }
    }
}
