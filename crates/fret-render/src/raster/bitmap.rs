//! Embedded bitmap strikes in sRGB or linear coverage.

#[cfg(feature = "raster-png")]
use std::io::Cursor;

use skrifa::{
    FontRef, GlyphId, MetadataProvider, Tag,
    bitmap::{
        BitmapData, BitmapFormat, BitmapGlyph, BitmapStrike, BitmapStrikes, MaskData, Origin,
    },
    instance::{LocationRef, Size},
    raw::{TableProvider, tables::sbix::Strike},
    string::StringId,
};
use smallvec::SmallVec;

use super::{MAX_RASTER_EXTENT, RasterContent, RasterImage, RasterPlacement, image::encode_color};

const MAX_SOURCE_EXTENT: u32 = 4096;
const MAX_BUFFER_BYTES: usize = 32 * 1024 * 1024;

pub(super) fn color_strikes<'a>(
    font: &FontRef<'a>,
    size: Size,
    glyph: GlyphId,
) -> impl Iterator<Item = BitmapGlyph<'a>> {
    strikes(
        font,
        size,
        glyph,
        [BitmapFormat::Sbix, BitmapFormat::Cbdt],
        |data| matches!(data, BitmapData::Png(_) | BitmapData::Bgra(_)),
    )
}

pub(super) fn alpha_strikes<'a>(
    font: &FontRef<'a>,
    size: Size,
    glyph: GlyphId,
) -> impl Iterator<Item = BitmapGlyph<'a>> {
    strikes(
        font,
        size,
        glyph,
        [BitmapFormat::Ebdt, BitmapFormat::Cbdt],
        |data| matches!(data, BitmapData::Mask(_)),
    )
}

fn strikes<'a>(
    font: &FontRef<'a>,
    size: Size,
    glyph: GlyphId,
    formats: [BitmapFormat; 2],
    accepts: impl Fn(&BitmapData<'a>) -> bool,
) -> impl Iterator<Item = BitmapGlyph<'a>> {
    let font = font.clone();
    let size = size.ppem().unwrap_or(f32::MAX);
    formats.into_iter().flat_map(move |format| {
        let mut candidates = SmallVec::<[(usize, BitmapGlyph<'a>); 4]>::new();
        if let Some(strikes) = BitmapStrikes::with_format(&font, format) {
            let sbix = matches!(format, BitmapFormat::Sbix)
                .then(|| font.sbix().ok())
                .flatten();
            candidates.extend((0..strikes.len()).filter_map(|index| {
                let strike = strikes.get(index)?;
                let bitmap = strike.get(glyph).or_else(|| {
                    let raw = sbix.as_ref()?.strikes().get(index).ok()?;
                    sbix_alias(&font, &strike, &raw, glyph)
                })?;
                (bitmap.ppem_x > 0.0 && bitmap.ppem_y > 0.0 && accepts(&bitmap.data))
                    .then_some((index, bitmap))
            }));
            // Exact match, nearest larger strike, then nearest smaller strike.
            candidates.sort_unstable_by(|(ia, a), (ib, b)| {
                let priority = |ppem: f32| (ppem < size, (ppem - size).abs());
                let (a_smaller, a_distance) = priority(a.ppem_y);
                let (b_smaller, b_distance) = priority(b.ppem_y);
                a_smaller
                    .cmp(&b_smaller)
                    .then_with(|| a_distance.total_cmp(&b_distance))
                    .then_with(|| ia.cmp(ib))
            });
        }
        candidates.into_iter().map(|(_, bitmap)| bitmap)
    })
}

fn sbix_alias<'a>(
    font: &FontRef<'a>,
    strike: &BitmapStrike<'a>,
    raw: &Strike<'a>,
    glyph: GlyphId,
) -> Option<BitmapGlyph<'a>> {
    const DUPE: Tag = Tag::new(b"dupe");
    let original = raw.glyph_data(glyph).ok()??;
    if original.graphic_type() != DUPE {
        return None;
    }
    const MAX_ALIASES: usize = 32;
    let mut visited = SmallVec::<[GlyphId; MAX_ALIASES]>::new();
    let mut id = glyph;
    let mut entry = original.clone();
    while entry.graphic_type() == DUPE {
        if visited.len() == MAX_ALIASES || visited.contains(&id) {
            return None;
        }
        visited.push(id);
        let pointer = entry.data().try_into().ok()?;
        id = GlyphId::from(u16::from_be_bytes(pointer));
        entry = raw.glyph_data(id).ok()??;
    }
    let mut bitmap = strike.get(id)?;
    let bounds = || {
        let glyf = font.glyf().ok()?;
        let entry = font.loca(None).ok()?.get(glyph, &glyf)?;
        let outline = entry.glyph()?;
        (outline.number_of_contours() != 0).then(|| f32::from(outline.y_min()))
    };
    (bitmap.bearing_x, bitmap.bearing_y) = bounds().map_or((0.0, 0.0), |bottom| {
        let metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
        (metrics.left_side_bearing(glyph).unwrap_or_default(), bottom)
    });
    bitmap.inner_bearing_x = f32::from(original.origin_offset_x());
    bitmap.inner_bearing_y = f32::from(original.origin_offset_y());
    Some(bitmap)
}

#[derive(Debug, PartialEq, Eq)]
struct Dimensions {
    source: [u32; 2],
    target: [u32; 2],
}

impl Dimensions {
    fn new(source: [u32; 2], scale: [f32; 2], channels: usize) -> Option<Self> {
        let target = std::array::from_fn(|axis| (source[axis] as f32 * scale[axis]) as u32);
        if !valid_size(source, MAX_SOURCE_EXTENT) || !valid_size(target, MAX_RASTER_EXTENT) {
            return None;
        }
        let buffers = [source, [target[0], source[1]], target];
        buffers
            .into_iter()
            .all(|[w, h]| w as usize * h as usize * channels <= MAX_BUFFER_BYTES)
            .then_some(Self { source, target })
    }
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
        let (Dimensions { source, target }, content) = self.decode(strike, scale)?;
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

    fn decode(
        &mut self,
        strike: &BitmapGlyph<'_>,
        scale: [f32; 2],
    ) -> Option<(Dimensions, RasterContent)> {
        let [width, height] = [strike.width, strike.height];
        self.decoded.clear();
        if let BitmapData::Png(bytes) = strike.data {
            return decode_png(bytes, scale, &mut self.decoded)
                .map(|size| (size, RasterContent::Color));
        }
        let channels = if matches!(strike.data, BitmapData::Bgra(_)) {
            4
        } else {
            1
        };
        let dimensions = Dimensions::new([width, height], scale, channels)?;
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
        Some((dimensions, content))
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
fn decode_png(bytes: &[u8], scale: [f32; 2], out: &mut Vec<u8>) -> Option<Dimensions> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    decoder.set_limits(png::Limits {
        bytes: MAX_BUFFER_BYTES,
    });
    let header = decoder.read_header_info().ok()?;
    let size = Dimensions::new([header.width, header.height], scale, 4)?;
    let mut reader = decoder.read_info().ok()?;
    let len = reader
        .output_buffer_size()
        .filter(|len| *len <= MAX_BUFFER_BYTES)?;
    out.resize(len, 0);
    let frame = reader.next_frame(out).ok()?;
    if size.source != [frame.width, frame.height] {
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
fn decode_png(_bytes: &[u8], _scale: [f32; 2], _out: &mut Vec<u8>) -> Option<Dimensions> {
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
            decoder.decode(&strike, [1.0; 2]),
            Some((
                Dimensions::new([2, 1], [1.0; 2], 4).unwrap(),
                RasterContent::Color
            ))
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
            assert_eq!(
                decode_png(&bytes, [1.0; 2], &mut decoded),
                Dimensions::new([1, 1], [1.0; 2], 4)
            );
            assert_eq!(decoded, expected);
        }
    }

    type TestStrike<'a> = (u16, &'a [([u8; 4], &'a [u8])]);

    fn sbix_font(glyphs: u16, strikes: &[TestStrike<'_>]) -> Vec<u8> {
        let header_len = 8 + 4 * strikes.len();
        let mut sbix = vec![0, 1, 0, 1];
        sbix.extend((strikes.len() as u32).to_be_bytes());
        sbix.resize(header_len, 0);
        for (i, (ppem, images)) in strikes.iter().enumerate() {
            assert_eq!(images.len(), usize::from(glyphs));
            let start = sbix.len();
            sbix[8 + i * 4..12 + i * 4].copy_from_slice(&(start as u32).to_be_bytes());
            sbix.extend(ppem.to_be_bytes());
            sbix.extend(72_u16.to_be_bytes());
            let offsets = sbix.len();
            sbix.resize(offsets + 4 * (images.len() + 1), 0);
            for (i, (tag, bytes)) in images.iter().enumerate() {
                let offset = (sbix.len() - start) as u32;
                sbix[offsets + i * 4..offsets + (i + 1) * 4].copy_from_slice(&offset.to_be_bytes());
                let origin: [i16; 2] = if tag == b"dupe" { [5, -3] } else { [0; 2] };
                sbix.extend(origin.into_iter().flat_map(i16::to_be_bytes));
                sbix.extend(tag);
                sbix.extend_from_slice(bytes);
            }
            let last = offsets + 4 * images.len();
            let len = (sbix.len() - start) as u32;
            sbix[last..last + 4].copy_from_slice(&len.to_be_bytes());
        }
        let mut font = vec![0, 1, 0, 0, 0, 2, 0, 32, 0, 1, 0, 0];
        for (tag, offset, len) in [(b"maxp", 44_u32, 6_u32), (b"sbix", 52, sbix.len() as u32)] {
            font.extend(tag);
            font.extend([0; 4]);
            font.extend(offset.to_be_bytes());
            font.extend(len.to_be_bytes());
        }
        font.extend([0, 0, 0x50, 0]);
        font.extend(glyphs.to_be_bytes());
        font.extend([0; 2]);
        font.extend(sbix);
        font
    }

    #[test]
    fn sbix_follows_aliases_with_local_origins_and_rejects_cycles_and_excess_depth() {
        let mut header = [0; 24];
        header[16..20].copy_from_slice(&4_u32.to_be_bytes());
        header[20..24].copy_from_slice(&8_u32.to_be_bytes());
        let mut records = vec![
            (*b"dupe", &[0, 1][..]),
            (*b"dupe", &[0, 2][..]),
            (*b"png ", &header[..]),
            (*b"dupe", &[0, 4][..]),
            (*b"dupe", &[0, 3][..]),
        ];
        let chain: Vec<_> = (6..=39_u16).map(u16::to_be_bytes).collect();
        records.extend(chain.iter().map(|id| (*b"dupe", id.as_slice())));
        records.push((*b"png ", &header));
        let font = sbix_font(records.len() as u16, &[(32, &records)]);
        let face = FontRef::new(&font).unwrap();
        let bitmap = color_strikes(&face, Size::new(32.0), GlyphId::new(0))
            .next()
            .unwrap();
        assert_eq!([bitmap.width, bitmap.height], [4, 8]);
        assert_eq!(
            [bitmap.inner_bearing_x, bitmap.inner_bearing_y],
            [5.0, -3.0]
        );
        for id in [3, 4, 5] {
            assert!(
                color_strikes(&face, Size::new(32.0), GlyphId::new(id))
                    .next()
                    .is_none()
            );
        }
        assert!(
            color_strikes(&face, Size::new(32.0), GlyphId::new(7))
                .next()
                .is_some()
        );
    }

    #[cfg(feature = "raster-png")]
    #[test]
    fn scaler_retries_a_larger_strike_in_the_same_table_after_failed_decode() {
        use crate::{
            FontScope, FontSource, GlyphKey,
            raster::{GlyphRasterizer, GlyphVariant},
        };

        let mut valid = Vec::new();
        png::Encoder::new(&mut valid, 2, 2)
            .write_header()
            .unwrap()
            .write_image_data(&[255; 4])
            .unwrap();
        let bad = &valid[..33];
        let font = sbix_font(
            1,
            &[
                (24, &[(*b"png ", &valid)]),
                (12, &[(*b"png ", &valid)]),
                (16, &[(*b"png ", bad)]),
                (20, &[(*b"png ", &valid)]),
            ],
        );
        let face = FontRef::new(&font).unwrap();
        assert_eq!(
            color_strikes(&face, Size::new(16.0), GlyphId::new(0))
                .map(|strike| strike.ppem_y)
                .collect::<Vec<_>>(),
            [16.0, 20.0, 24.0, 12.0]
        );
        let source = FontSource {
            data: &font,
            index: 0,
            normalized_coords: &[],
            embolden: false,
            skew_degrees: None,
        };
        let variant = GlyphVariant {
            glyph: GlyphKey {
                font_id: 0,
                glyph_id: 0,
                size_px_q4: 16 * 16,
            },
            stroke_q4: 0,
            subpixel_x: 0,
            hint_mode: false,
        };
        let mut image = RasterImage::new();
        let bitmap = GlyphRasterizer::default()
            .scale(FontScope::new(0, 0), source, variant, 2048)
            .unwrap()
            .render_into(&mut image)
            .unwrap();
        assert_eq!([bitmap.bounds.width, bitmap.bounds.height], [1.0, 1.0]);
        assert_eq!(image.data, [255; 4]);
    }

    #[cfg(feature = "raster-png")]
    #[test]
    fn png_checks_header_and_scaled_dimensions_before_output_allocation() {
        fn png_header(width: u32, height: u32) -> Vec<u8> {
            let mut bytes = Vec::new();
            let mut encoder = png::Encoder::new(&mut bytes, width, height);
            encoder.set_color(png::ColorType::Rgba);
            drop(encoder.write_header().unwrap());
            bytes
        }
        for (width, height, scale) in [
            (4097, 1, [0.25, 1.0]),
            (1025, 1, [2.0, 1.0]),
            (4096, 4096, [0.5; 2]),
        ] {
            let png = png_header(width, height);
            let mut out = Vec::new();
            assert!(decode_png(&png, scale, &mut out).is_none());
            assert_eq!(out.capacity(), 0);
        }
    }
}
