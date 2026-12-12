//! Projection of the ABI's inheritable text metrics and leaf-only glyph paints.

use fret_core::{
    layout::Length,
    runtime::{LayoutNodeFlags as Flags, MetricField::Literal, TextMetrics},
    text::{Alignment, FontStyle, OverflowWrap, TextShadow, TextStroke},
};
use fret_loader::{
    LEN_TAG_STATIC_CALC, SafeBytes, SectionKind, TextStyleTokenSlots, blake3_64,
    schema::BuiltinProp,
};
use smol_str::SmolStr;

use super::{
    FretBundle, pools,
    rom::Binding,
    style::{Inputs, PixelUnits},
    vm,
};

const METRICS: [BuiltinProp; 10] = [
    BuiltinProp::FontFamily,
    BuiltinProp::FontSize,
    BuiltinProp::FontWeight,
    BuiltinProp::LineHeight,
    BuiltinProp::TextAlign,
    BuiltinProp::FontStyle,
    BuiltinProp::FontNumeric,
    BuiltinProp::LetterSpacing,
    BuiltinProp::Lang,
    BuiltinProp::OverflowWrap,
];
const ALIGNMENTS: [Alignment; 6] = [
    Alignment::Start,
    Alignment::End,
    Alignment::Left,
    Alignment::Right,
    Alignment::Center,
    Alignment::Justify,
];

#[derive(Default)]
pub(super) struct Typography {
    pub(super) metrics: TextMetrics,
    pub(super) overrides: Flags,
    pub(super) stroke: Option<TextStroke>,
    pub(super) shadow: Option<TextShadow>,
    names: [Option<Option<SmolStr>>; 2],
}

impl Typography {
    pub(super) fn pooled(
        &mut self,
        bundle: &FretBundle,
        binding: Binding,
        input: &Inputs<'_>,
        tree: &mut vm::Scratch<'_>,
        units: PixelUnits,
    ) -> bool {
        if binding.pool != 5 {
            return false;
        }
        let Some(record) = metric_record(bundle, binding.handle) else {
            return false;
        };
        for (index, raw) in record.as_chunks::<8>().0.iter().enumerate() {
            let [provenance, detail, _, _, a, b, c, d] = *raw;
            let bits = u32::from_le_bytes([a, b, c, d]);
            match provenance {
                1 => self.literal(index, u32::from(detail), bits, bundle, units, tree),
                2 | 3 => {
                    let Some((token, image, pools)) = input.token((bits >> 16) as u16, bits as u16)
                    else {
                        continue;
                    };
                    if provenance == 3 {
                        if token.tag == 12
                            && let Some(style) = pools.text_styles.get(token.words[0] as usize)
                            && let Some((unit, bits)) = style_member(*style, detail)
                        {
                            self.literal(index, unit, bits, image, units, tree);
                        }
                    } else {
                        match (index, token.tag) {
                            (0 | 8, 9) => self.name(index, image.string(token.words[0]), tree),
                            (1 | 7, 1) => self.literal(
                                index,
                                token.words[1],
                                token.words[0],
                                image,
                                units,
                                tree,
                            ),
                            (2, 3) if token.bits() <= 1000 => {
                                self.literal(index, 0, token.words[0], image, units, tree)
                            }
                            (3, 5) => self.literal(
                                index,
                                0,
                                (f64::from_bits(token.bits()) as f32).to_bits(),
                                image,
                                units,
                                tree,
                            ),
                            (4 | 5 | 6 | 9, 11) => {
                                self.literal(index, 0, token.words[0], image, units, tree)
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        true
    }

    fn name(&mut self, index: usize, name: Option<&str>, tree: &mut vm::Scratch<'_>) {
        let Some(tree) = tree.live() else {
            self.names[usize::from(index != 0)] = Some(name.map(Into::into));
            return;
        };
        if index == 0 {
            if let Some(id) = name.and_then(|name| tree.intern_theme_font_family(name)) {
                self.metrics.font_family = Literal(id);
                self.overrides.insert(Flags::OVERRIDE_FONT_FAMILY);
            }
        } else {
            self.metrics.lang = Literal(
                name.filter(|name| !name.is_empty())
                    .and_then(|name| tree.intern_theme_locale(name)),
            );
            self.overrides.insert(Flags::OVERRIDE_LANG);
        }
    }

    pub(super) fn publish_names(&mut self, tree: &mut fret_core::UiTree) {
        let mut tree = vm::Scratch::Live(tree);
        let [font, locale] = std::mem::take(&mut self.names);
        if let Some(name) = font {
            self.name(0, name.as_deref(), &mut tree);
        }
        if let Some(name) = locale {
            self.name(8, name.as_deref(), &mut tree);
        }
    }

    fn literal(
        &mut self,
        index: usize,
        unit: u32,
        bits: u32,
        bundle: &FretBundle,
        units: PixelUnits,
        tree: &mut vm::Scratch<'_>,
    ) {
        let flag = match index {
            0 => return self.name(index, bundle.font_family(bits), tree),
            1 | 7 => {
                let Some(length) = metric_length(bundle, unit, bits, units) else {
                    return;
                };
                if index == 1 {
                    self.metrics.font_size = Literal(length);
                    Flags::OVERRIDE_FONT_SIZE
                } else {
                    self.metrics.letter_spacing = Literal(length);
                    Flags::OVERRIDE_LETTER_SPACING
                }
            }
            2 if (1..=1000).contains(&bits) => {
                self.metrics.font_weight = Literal(bits as f32);
                Flags::OVERRIDE_FONT_WEIGHT
            }
            3 => {
                let height = f32::from_bits(bits);
                if !height.is_finite() || height <= 0.0 {
                    return;
                }
                self.metrics.line_height = Literal(height);
                Flags::OVERRIDE_LINE_HEIGHT
            }
            4 => {
                let Some(&align) = ALIGNMENTS.get(bits as usize) else {
                    return;
                };
                self.metrics.text_align = Literal(align);
                Flags::OVERRIDE_TEXT_ALIGN
            }
            5 if bits <= 1 => {
                self.metrics.font_style = Literal(if bits == 0 {
                    FontStyle::Normal
                } else {
                    FontStyle::Italic
                });
                Flags::OVERRIDE_FONT_STYLE
            }
            6 if bits <= 1 => {
                self.metrics.font_numeric = Literal(bits == 1);
                Flags::OVERRIDE_FONT_NUMERIC
            }
            8 => {
                return self.name(
                    index,
                    u16::try_from(bits).ok().and_then(|id| bundle.locale(id)),
                    tree,
                );
            }
            9 if bits <= 1 => {
                self.metrics.overflow_wrap = Literal(if bits == 0 {
                    OverflowWrap::Normal
                } else {
                    OverflowWrap::Anywhere
                });
                Flags::OVERRIDE_OVERFLOW_WRAP
            }
            _ => return,
        };
        self.overrides.insert(flag);
    }

    pub(super) fn evaluated(
        &mut self,
        prop: BuiltinProp,
        value: vm::ValueRef<'_>,
        bundle: &FretBundle,
        units: PixelUnits,
        tree: &mut vm::Scratch<'_>,
    ) {
        if prop == BuiltinProp::TextStyle {
            for (index, &prop) in METRICS.iter().enumerate().filter(|(index, _)| *index != 4) {
                if let Some(value) = value.field(index - usize::from(index > 4)) {
                    self.evaluated(prop, value, bundle, units, tree);
                }
            }
            return;
        }
        let Some(index) = METRICS.iter().position(|&metric| metric == prop) else {
            return;
        };
        let variant = |names: &[&str]| {
            let hash = value.as_u64()?;
            names
                .iter()
                .position(|name| blake3_64(name.as_bytes()) == hash)
                .map(|i| i as u32)
        };
        let pair = match index {
            0 | 8 => {
                return self.name(
                    index,
                    value
                        .as_text()
                        .and_then(|text| text.resolve(tree, bundle.text_bytes()))
                        .map(smol_str::SmolStr::new)
                        .as_deref(),
                    tree,
                );
            }
            1 | 7 => {
                let Some(length) = value.as_length() else {
                    return;
                };
                let projected = match length.to_core(units.density) {
                    Some(Length::Percent(_)) | None => {
                        units.for_font().pixels(length).map(Length::Px)
                    }
                    length => length,
                };
                if let Some(length) = projected {
                    if index == 1 {
                        self.metrics.font_size = Literal(length);
                        self.overrides.insert(Flags::OVERRIDE_FONT_SIZE);
                    } else {
                        self.metrics.letter_spacing = Literal(length);
                        self.overrides.insert(Flags::OVERRIDE_LETTER_SPACING);
                    }
                }
                return;
            }
            2 => value.as_i64().and_then(|n| u32::try_from(n).ok()),
            3 => value.as_f64().map(|n| (n as f32).to_bits()),
            4 => variant(&["start", "end", "left", "right", "center", "justify"]),
            5 => variant(&["normal", "italic"]),
            6 => variant(&["proportional", "tabular"]),
            9 => variant(&["normal", "anywhere"]),
            _ => None,
        };
        if let Some(bits) = pair {
            self.literal(index, 0, bits, bundle, units, tree);
        }
    }
}

fn metric_record(bundle: &FretBundle, id: u32) -> Option<&[u8]> {
    let offset = (id as usize).checked_mul(80)?.checked_add(16)?;
    SafeBytes(bundle.section(SectionKind::TextMetricsPool)?).slice(offset, 80)
}

pub(super) fn metric_tokens(
    bundle: &FretBundle,
    binding: Binding,
) -> impl Iterator<Item = (u16, u16)> {
    (binding.pool == 5)
        .then(|| metric_record(bundle, binding.handle))
        .flatten()
        .into_iter()
        .flat_map(|record| record.as_chunks::<8>().0)
        .filter_map(|&[provenance, _, _, _, a, b, c, d]| {
            matches!(provenance, 2 | 3)
                .then_some((u16::from_le_bytes([c, d]), u16::from_le_bytes([a, b])))
        })
}

fn style_member(style: TextStyleTokenSlots, member: u8) -> Option<(u32, u32)> {
    if style.present_mask & (1 << member) == 0 {
        return None;
    }
    Some(match member {
        0 => (0, style.font_family_id),
        1 => style.font_size_parts,
        2 => (0, u32::from(style.font_weight)),
        3 => (0, style.line_height_bits),
        4 => (0, u32::from(style.font_style)),
        5 => (0, u32::from(style.font_numeric)),
        6 => style.letter_spacing_parts,
        7 => (0, u32::from(style.locale_id)),
        8 => (0, u32::from(style.overflow_wrap)),
        _ => return None,
    })
}

fn metric_length(bundle: &FretBundle, unit: u32, bits: u32, units: PixelUnits) -> Option<Length> {
    let units = units.for_font();
    let density = units.density;
    if unit != LEN_TAG_STATIC_CALC {
        let length = pools::length(u64::from(unit) << 32 | u64::from(bits), density)?;
        return if matches!(length, Length::Percent(_)) {
            units.core_pixels(length).map(Length::Px)
        } else {
            Some(length)
        };
    }
    let mut reader = super::rom::Reader::new(bundle.section(SectionKind::SizingAndCalcPool)?);
    let clamps = reader.record(16).ok()?.u32_le(0)?;
    reader.take(clamps as usize, 24).ok()?;
    for index in 0..=bits {
        let count = reader.record(4).ok()?.u8_at(0)?;
        let terms = reader.take(usize::from(count), 8).ok()?;
        if index == bits {
            let mut total = 0.0;
            for term in terms.0.as_chunks::<8>().0 {
                let raw = SafeBytes(term);
                total += units.core_pixels(pools::length(
                    u64::from(raw.u32_le(0)?) << 32 | u64::from(raw.u32_le(4)?),
                    density,
                )?)?;
            }
            return total.is_finite().then_some(Length::Px(total));
        }
    }
    None
}
