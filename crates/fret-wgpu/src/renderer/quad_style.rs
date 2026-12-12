use fret_render::{
    BackgroundClip, BorderColors, BorderStyle, BorderWidths, BoxShadow, Color, Corners,
    GradientColorSpace, GradientStop, GradientView, MAX_BOX_SHADOWS, MAX_GRADIENT_STOPS, PixelSnap,
    QuadDecorationView, Rect,
};

use super::instances::{QuadContour, Word, unit_opacity};
use super::{Bounds, Matrix, affine_xy};

const SIMPLE_PRIMITIVE_FLAG: u32 = 1;
const OUTSET_AA_FLAG: u32 = 2;
const RING_FLAG: u32 = 4;
const PROJECTED_AA_FLAG: u32 = 8;
const DASHED_FLAG: u32 = 1;
const PADDING_BOX_CLIP_FLAG: u32 = 2;
const PER_SIDE_BORDER_COLOR_FLAG: u32 = 1 << 14;

pub(super) struct PackedQuadStyle<'a> {
    pub(super) effects: [f32; 4],
    pub(super) contour: Option<QuadContour>,
    pub(super) decoration: Option<PackedDecoration<'a>>,
}

impl PackedQuadStyle<'_> {
    #[inline]
    pub(super) fn has_ring(&self) -> bool {
        self.effects[1].to_bits() & RING_FLAG != 0
    }

    /// Bounds the local paint during prepare using the nominal screen scale.
    #[inline]
    pub(super) fn padded_bounds(
        &self,
        bounds: Rect,
        scale: f32,
        transform: &Matrix,
    ) -> Option<Bounds> {
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return None;
        }
        let [_, bits, _, mut pad] = self.effects;
        let flags = bits.to_bits();
        if flags & OUTSET_AA_FLAG != 0 {
            pad += 1.5 / scale.max(0.00001);
        }
        let [pad_x, pad_y] = if flags & PROJECTED_AA_FLAG != 0 && affine_xy(*transform) {
            projected_padding(scale, transform).map(|extra| pad + extra)
        } else {
            [pad; 2]
        };
        let min = [bounds.x - pad_x, bounds.y - pad_y];
        let max = [
            bounds.x + bounds.width + pad_x,
            bounds.y + bounds.height + pad_y,
        ];
        [bounds.width + 2.0 * pad_x, bounds.height + 2.0 * pad_y]
            .into_iter()
            .chain(min)
            .chain(max)
            .all(f32::is_finite)
            .then_some(Bounds { min, max })
    }
}

fn projected_padding(scale: f32, transform: &Matrix) -> [f32; 2] {
    let [x, y, ..] = transform;
    let [xx, xy, yx, yy] = [x[0], x[1], y[0], y[1]].map(f64::from);
    let area = (xx * yy - xy * yx).abs();
    if area == 0.0 {
        return [0.0; 2];
    }
    // An axis's normal scale is the projected area divided by the other axis's length.
    let margin = 1.5 / (area * f64::from(scale));
    let pad = [
        (yx.hypot(yy) * margin) as f32,
        (xx.hypot(xy) * margin) as f32,
    ];
    if pad.into_iter().all(f32::is_finite) {
        pad
    } else {
        [0.0; 2]
    }
}

#[inline]
pub(super) fn plain_quad_style(opacity: f32) -> [f32; 4] {
    [
        0.0,
        f32::from_bits(SIMPLE_PRIMITIVE_FLAG),
        unit_opacity(opacity),
        0.0,
    ]
}

#[inline]
pub(super) fn pack_quad_style(
    border_color: Color,
    border_width: BorderWidths,
    corners: Corners,
    opacity: f32,
    decoration: Option<(QuadDecorationView<'_>, bool)>,
    snap: Option<PixelSnap>,
    projected: bool,
) -> PackedQuadStyle<'_> {
    let opacity = unit_opacity(opacity);
    let widths = border_width.0.map(|width| finite_length(width).max(0.0));
    let radii = [
        corners.top_left,
        corners.top_right,
        corners.bottom_right,
        corners.bottom_left,
    ]
    .map(|radius| finite_length(radius).max(0.0));
    let mut pad = 0.0;
    let mut flags = if projected { PROJECTED_AA_FLAG } else { 0 };
    let mut extra = None;
    if let Some((decoration, ring_visible)) = decoration {
        let mut ring_width = finite_length(decoration.ring_width).max(0.0);
        let mut ring_offset = finite_length(decoration.ring_offset);
        let ring = if ring_visible {
            premultiplied(decoration.ring_color)
        } else {
            [0.0; 4]
        };
        let (ring, ring_width, ring_offset) = if ring_width > 0.0 && ring[3] > 0.0 {
            if let Some([x, y]) = snap.map(PixelSnap::density)
                && x == y
                && x.is_finite()
                && x > 0.0
            {
                let scale = f64::from(x);
                let inner = (f64::from(ring_offset) * scale).round();
                let outer = ((f64::from(ring_offset) + f64::from(ring_width)) * scale).round();
                let width = (outer - inner).max(1.0) / scale;
                let offset = inner / scale;
                if (12.0 * width as f32).is_finite() && (12.0 * offset as f32).is_finite() {
                    ring_width = width as f32;
                    ring_offset = offset as f32;
                }
            }
            flags |= RING_FLAG;
            (ring, ring_width, ring_offset)
        } else {
            ([0.0; 4], 0.0, 0.0)
        };
        let shadows = &decoration.shadows[..decoration.shadows.len().min(MAX_BOX_SHADOWS)];
        pad = shadows
            .iter()
            .fold((ring_offset + ring_width).max(0.0), |pad, shadow| {
                pad.max(shadow.outer_outset())
            });
        let features = (u32::from(decoration.border_style == BorderStyle::Dashed) * DASHED_FLAG)
            | (u32::from(decoration.background_clip == BackgroundClip::PaddingBox)
                * PADDING_BOX_CLIP_FLAG)
            | (u32::from(decoration.border_colors.is_some()) * PER_SIDE_BORDER_COLOR_FLAG);
        let gradient = decoration
            .gradient
            .filter(|gradient| !gradient.stops().is_empty());
        if features != 0 || ring_width > 0.0 || !shadows.is_empty() || gradient.is_some() {
            extra = Some(PackedDecoration {
                ring,
                ring_width,
                ring_offset,
                features,
                border_colors: decoration.border_colors,
                shadows,
                gradient,
                snap,
            });
        }
    }
    if !projected && (pad > 0.0 || flags & RING_FLAG != 0) {
        flags |= OUTSET_AA_FLAG;
    }
    if !projected && extra.is_none() && widths == [0.0; 4] && radii == [0.0; 4] {
        flags |= SIMPLE_PRIMITIVE_FLAG;
    }
    PackedQuadStyle {
        effects: [0.0, f32::from_bits(flags), opacity, pad],
        contour: (widths != [0.0; 4] || radii != [0.0; 4]).then_some(QuadContour {
            border_color: border_color.to_array(),
            widths,
            radii,
        }),
        decoration: extra,
    }
}

pub(super) struct PackedDecoration<'a> {
    ring: [f32; 4],
    ring_width: f32,
    ring_offset: f32,
    features: u32,
    border_colors: Option<BorderColors>,
    shadows: &'a [BoxShadow],
    gradient: Option<GradientView<'a>>,
    snap: Option<PixelSnap>,
}

impl PackedDecoration<'_> {
    pub(super) fn write(&self, words: &mut Vec<Word>) {
        let inset_mask = self
            .shadows
            .iter()
            .enumerate()
            .fold(0, |mask, (index, shadow)| {
                mask | (u32::from(shadow.inset) << index)
            });
        let base = words.len();
        words.push(self.ring.map(f32::to_bits));
        words.push([self.ring_width.to_bits(), self.ring_offset.to_bits(), 0, 0]);
        let gradient_meta = self
            .gradient
            .map_or(0, |gradient| write_gradient(words, gradient));
        let gradient_words = (words.len() - base - 2) as u32;
        words[base + 1][2] =
            self.features | ((self.shadows.len() as u32) << 2) | gradient_meta | (inset_mask << 16);
        words[base + 1][3] = gradient_words;
        for (index, shadow) in self.shadows.iter().enumerate() {
            let shadow = shadow.resolve(self.snap);
            let [spread_x, spread_y] = shadow.spread;
            // An anisotropically snapped hard inset uses the blur word for its Y spread.
            let blur_or_spread_y = if spread_x != spread_y {
                words[base + 1][2] |= 1 << (24 + index);
                spread_y
            } else {
                shadow.blur
            };
            words.push(premultiplied(shadow.color).map(f32::to_bits));
            words.push(
                [
                    shadow.offset[0],
                    shadow.offset[1],
                    blur_or_spread_y,
                    spread_x,
                ]
                .map(f32::to_bits),
            );
        }
        if let Some(colors) = self.border_colors {
            words.extend(
                colors
                    .to_array()
                    .map(|color| premultiplied(color).map(f32::to_bits)),
            );
        }
    }
}

fn write_gradient(words: &mut Vec<Word>, gradient: GradientView<'_>) -> u32 {
    let center_coord = |value: f32| {
        if value.is_finite() {
            finite_length(value)
        } else {
            0.5
        }
    };
    let (kind, params) = match gradient {
        GradientView::Linear { angle, .. } => {
            let (sin, cos) = finite_length(angle).sin_cos();
            (1, [cos, sin, 0.0, 0.0])
        }
        GradientView::Radial { center, radius, .. } => {
            let [cx, cy] = center.map(center_coord);
            let [rx, ry] = radius.map(|value| {
                if value.is_finite() {
                    finite_length(value).max(0.00001)
                } else {
                    0.5
                }
            });
            (2, [cx, cy, rx, ry])
        }
        GradientView::Conic {
            center,
            start_angle,
            ..
        } => {
            let [cx, cy] = center.map(center_coord);
            let turns = (finite_length(start_angle) / std::f32::consts::TAU).rem_euclid(1.0);
            (3, [cx, cy, turns, 0.0])
        }
    };
    let space = gradient.color_space();
    let space_bits = match space {
        GradientColorSpace::Linear => 0,
        GradientColorSpace::Srgb => 1,
        GradientColorSpace::Oklab => 2,
    };
    let mut sorted = [GradientStop {
        color: Color::TRANSPARENT,
        offset: 0.0,
    }; MAX_GRADIENT_STOPS];
    let count = gradient.stops().len().min(MAX_GRADIENT_STOPS);
    let stops = &mut sorted[..count];
    stops.copy_from_slice(&gradient.stops()[..count]);
    for stop in stops.iter_mut() {
        stop.offset = unit_opacity(stop.offset) + 0.0;
    }
    stops.sort_by(|left, right| left.offset.total_cmp(&right.offset));
    words.push(params.map(f32::to_bits));
    words.extend(
        stops
            .iter()
            .map(|stop| gradient_color(stop.color, space).map(f32::to_bits)),
    );
    words.extend(stops.chunks(4).map(|chunk| {
        let mut offsets = [0; 4];
        for (offset, stop) in offsets.iter_mut().zip(chunk) {
            *offset = stop.offset.to_bits();
        }
        offsets
    }));
    (kind << 6) | ((count as u32) << 8) | (space_bits << 12)
}

fn gradient_color(color: Color, space: GradientColorSpace) -> [f32; 4] {
    let alpha = unit_opacity(color.a);
    if alpha == 0.0 {
        return [0.0; 4];
    }
    let rgb = [color.r, color.g, color.b].map(|value| if value.is_finite() { value } else { 0.0 });
    let rgb = match space {
        GradientColorSpace::Linear => rgb,
        GradientColorSpace::Srgb => rgb.map(|value| {
            if value <= 0.003_130_8 {
                12.92 * value
            } else {
                1.055 * value.powf(1.0 / 2.4) - 0.055
            }
        }),
        GradientColorSpace::Oklab => linear_to_oklab(rgb),
    };
    [rgb[0] * alpha, rgb[1] * alpha, rgb[2] * alpha, alpha]
}

fn linear_to_oklab([red, green, blue]: [f32; 3]) -> [f32; 3] {
    let light = (0.412_221_46 * red + 0.536_332_55 * green + 0.051_445_995 * blue).cbrt();
    let medium = (0.211_903_5 * red + 0.680_699_5 * green + 0.107_396_96 * blue).cbrt();
    let short = (0.088_302_46 * red + 0.281_718_85 * green + 0.629_978_7 * blue).cbrt();
    [
        0.210_454_26 * light + 0.793_617_8 * medium - 0.004_072_047 * short,
        1.977_998_5 * light - 2.428_592_2 * medium + 0.450_593_7 * short,
        0.025_904_037 * light + 0.782_771_77 * medium - 0.808_675_77 * short,
    ]
}

fn finite_length(value: f32) -> f32 {
    // The padded span can include twice the sum of three blur lengths, offset and spread.
    if (12.0 * value).is_finite() {
        value
    } else {
        0.0
    }
}

fn premultiplied(color: Color) -> [f32; 4] {
    let alpha = unit_opacity(color.a);
    let channel = |value: f32| {
        if value.is_finite() {
            value * alpha
        } else {
            0.0
        }
    };
    [channel(color.r), channel(color.g), channel(color.b), alpha]
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_render::{Affine2d, Gradient, QuadDecoration};

    fn words_for(decoration: &QuadDecoration) -> Vec<Word> {
        let mut words = Vec::new();
        if let Some(decoration) = pack_quad_style(
            Color::WHITE,
            BorderWidths::all(2.0),
            Corners::default(),
            1.0,
            Some((decoration.as_view(), true)),
            None,
            false,
        )
        .decoration
        {
            decoration.write(&mut words);
        }
        words
    }

    #[test]
    fn decoration_abi_packs_a_sorted_gradient_before_the_complete_shadow_stack() {
        let decoration = QuadDecoration {
            ring_width: 2.0,
            ring_offset: 1.0,
            ring_color: Color::WHITE.modulate_alpha(0.25),
            background_clip: BackgroundClip::PaddingBox,
            border_style: BorderStyle::Dashed,
            border_colors: None,
            gradient: Some(Gradient::Radial {
                center: [0.25, 0.75],
                radius: [0.5, 0.25],
                stops: [
                    (1.5, Color::WHITE),
                    (0.5, Color::BLACK),
                    (-1.0, Color::WHITE.modulate_alpha(0.0)),
                    (0.5, Color::WHITE),
                    (0.2, Color::BLACK),
                ]
                .map(|(offset, color)| GradientStop { offset, color })
                .into_iter()
                .collect(),
                color_space: GradientColorSpace::Srgb,
            }),
            shadows: (0..MAX_BOX_SHADOWS)
                .map(|index| BoxShadow {
                    offset: [0.0, index as f32 + 1.0],
                    blur: -0.0,
                    color: Color::WHITE.modulate_alpha(0.5),
                    inset: index % 2 == 1,
                    ..Default::default()
                })
                .collect(),
        };
        let words = words_for(&decoration);
        let meta = 0b1010_1010 << 16 | 1 << 12 | 5 << 8 | 2 << 6 | 8 << 2 | 3;
        assert_eq!(words.len(), 2 + 8 + MAX_BOX_SHADOWS * 2);
        assert_eq!(words[0].map(f32::from_bits), [0.25; 4]);
        assert_eq!(words[1], [2.0_f32.to_bits(), 1.0_f32.to_bits(), meta, 8]);
        assert_eq!(words[2].map(f32::from_bits), [0.25, 0.75, 0.5, 0.25]);
        assert_eq!(words[3], [0; 4]);
        assert_eq!(words[5].map(f32::from_bits), [0.0, 0.0, 0.0, 1.0]);
        assert!((f32::from_bits(words[6][0]) - 1.0).abs() < 1e-6);
        assert_eq!(words[8].map(f32::from_bits), [0.0, 0.2, 0.5, 0.5]);
        assert_eq!(words[9].map(f32::from_bits), [1.0, 0.0, 0.0, 0.0]);
        let (shadows, remainder) = words[10..].as_chunks::<2>();
        assert!(remainder.is_empty());
        for (index, pair) in shadows.iter().enumerate() {
            assert_eq!(pair[0].map(f32::from_bits), [0.5; 4]);
            assert_eq!(pair[1], [0, (index as f32 + 1.0).to_bits(), 0, 0]);
        }
    }

    #[test]
    fn four_premultiplied_border_words_follow_the_gradient_and_shadows() {
        let colors = BorderColors {
            left: Color::from_linear(1.0, 0.0, 0.0, 0.5),
            right: Color::from_linear(0.0, 1.0, 0.0, 0.75),
            top: Color::from_linear(0.0, 0.0, 1.0, 1.0),
            bottom: Color::TRANSPARENT,
        };
        let decoration = QuadDecoration {
            gradient: Some(Gradient::Linear {
                angle: 0.0,
                stops: [GradientStop {
                    offset: 0.0,
                    color: Color::WHITE,
                }]
                .into_iter()
                .collect(),
                color_space: GradientColorSpace::Linear,
            }),
            shadows: [
                BoxShadow::default(),
                BoxShadow {
                    inset: true,
                    ..Default::default()
                },
            ]
            .into_iter()
            .collect(),
            ..QuadDecoration::default()
        };
        let old = words_for(&decoration);
        let words = words_for(&QuadDecoration {
            border_colors: Some(colors),
            ..decoration
        });
        let mut expected = old;
        assert_eq!(expected[1][2] & PER_SIDE_BORDER_COLOR_FLAG, 0);
        expected[1][2] |= PER_SIDE_BORDER_COLOR_FLAG;
        assert_eq!(expected.len(), 2 + expected[1][3] as usize + 2 * 2);
        expected.extend(
            [
                [0.5_f32, 0.0, 0.0, 0.5],
                [0.0, 0.75, 0.0, 0.75],
                [0.0, 0.0, 1.0, 1.0],
                [0.0; 4],
            ]
            .map(|word| word.map(f32::to_bits)),
        );
        assert_eq!(words, expected);
    }

    #[test]
    fn gradient_payload_uses_zero_words_when_absent_and_three_for_a_single_stop() {
        let mut decoration = QuadDecoration {
            background_clip: BackgroundClip::PaddingBox,
            ..Default::default()
        };
        assert_eq!(
            words_for(&decoration),
            [[0; 4], [0, 0, PADDING_BOX_CLIP_FLAG, 0]]
        );
        decoration.gradient = Some(Gradient::Conic {
            center: [0.5; 2],
            start_angle: -std::f32::consts::FRAC_PI_2,
            stops: [GradientStop {
                offset: f32::NAN,
                color: Color::BLACK,
            }]
            .into_iter()
            .collect(),
            color_space: GradientColorSpace::Oklab,
        });
        let words = words_for(&decoration);
        assert_eq!(words.len(), 5);
        assert_eq!(
            words[1][2..],
            [2 << 12 | 1 << 8 | 3 << 6 | PADDING_BOX_CLIP_FLAG, 3]
        );
        assert_eq!(words[2].map(f32::from_bits), [0.5, 0.5, 0.75, 0.0]);
        assert_eq!(words[3].map(f32::from_bits), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(words[4], [0; 4]);
        assert!(words_for(&QuadDecoration::default()).is_empty());
    }

    #[test]
    fn quad_padding_is_the_union_of_all_visible_outer_effects() {
        let mut decoration = QuadDecoration {
            ring_offset: 5.0,
            ring_width: 5.0,
            ring_color: Color::WHITE,
            shadows: [
                BoxShadow {
                    offset: [1.0, -4.0],
                    blur: 2.0,
                    spread: 3.0,
                    color: Color::WHITE,
                    inset: false,
                },
                BoxShadow {
                    offset: [-6.0, 1.0],
                    blur: 1.0,
                    spread: -2.0,
                    color: Color::WHITE,
                    inset: false,
                },
                BoxShadow {
                    blur: 80.0,
                    color: Color::WHITE,
                    inset: true,
                    ..Default::default()
                },
                BoxShadow {
                    blur: 80.0,
                    ..Default::default()
                },
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        fn pack(decoration: &QuadDecoration) -> PackedQuadStyle<'_> {
            pack_quad_style(
                Color::TRANSPARENT,
                BorderWidths::default(),
                Corners::default(),
                1.0,
                Some((decoration.as_view(), true)),
                None,
                false,
            )
        }
        let packed = pack(&decoration);
        assert_eq!(packed.effects[3], 13.0);
        let bounds = packed
            .padded_bounds(
                Rect::new(20.0, 30.0, 12.0, 8.0),
                1.5,
                &super::super::IDENTITY,
            )
            .unwrap();
        assert_eq!((bounds.min, bounds.max), ([6.0, 16.0], [46.0, 52.0]));
        decoration.ring_width = 10.0;
        assert_eq!(pack(&decoration).effects[3], 15.0);
    }

    #[test]
    fn ring_snaps_both_edges_and_keeps_positive_width_at_fractional_dpi() {
        let pack = |ring_width, ring_offset, scale: Option<f32>| {
            let decoration = QuadDecoration {
                ring_width,
                ring_offset,
                ring_color: Color::WHITE,
                ..Default::default()
            };
            let style = pack_quad_style(
                Color::TRANSPARENT,
                BorderWidths::default(),
                Corners::default(),
                1.0,
                Some((decoration.as_view(), true)),
                scale.and_then(|scale| PixelSnap::new(scale, Affine2d::IDENTITY)),
                false,
            );
            let ring = style.has_ring();
            let decoration = style.decoration.unwrap();
            (decoration.ring_width, decoration.ring_offset, ring)
        };
        let scale = 1.5;
        for (width, offset, inner_px, outer_px) in [(1.6, 0.8, 1.0, 4.0), (0.1, 0.2, 0.0, 1.0)] {
            let (width, offset, ring) = pack(width, offset, Some(scale));
            assert!((offset * scale - inner_px).abs() < 1e-6);
            assert!(((offset + width) * scale - outer_px).abs() < 1e-6);
            assert!(ring);
        }
        assert_eq!(pack(1.6, 0.8, None), (1.6, 0.8, true));
    }
}
