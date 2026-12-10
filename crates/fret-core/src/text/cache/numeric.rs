mod font_proof;

use std::collections::VecDeque;

use fret_render::{GlyphKey, PositionedGlyph};
use parley::{PositionedLayoutItem, fontique::QueryFont, layout::Glyph};
use smallvec::SmallVec;

use super::{
    Alignment, AvailableSpace, CapTrim, FirstLine, Length, MeasuredText, ResolvedTextStyle,
    TextDirection, TextLayout, TextShaper, TextStyle, text_block,
};

const MAX_PROFILES: usize = 8;
const MAX_COUNTER_BYTES: usize = 64;
const DIGITS: u128 = 0x3ff_u128 << b'0';

#[derive(Clone, Copy, Debug)]
pub(super) struct NumericLine {
    pub scale: f32,
    pub advance: f32,
    pub height: f32,
    pub trim: Option<CapTrim>,
    pub measured: MeasuredText,
}

impl NumericLine {
    pub(super) fn fits(self, style: ResolvedTextStyle<'_>, width: AvailableSpace) -> bool {
        match width {
            AvailableSpace::MaxContent => true,
            AvailableSpace::MinContent => !style.wraps(),
            AvailableSpace::Definite(width) => {
                (!style.wraps() && !style.text_overflow.is_ellipsis())
                    || (width * self.scale).max(0.0) >= self.advance
            }
        }
    }
}

struct Profile {
    style: TextStyle,
    repertoire: u128,
    scale: f32,
    glyphs: Option<NumericGlyphs>,
}

#[derive(Default)]
pub(super) struct NumericProfiles(VecDeque<Profile>);

struct NumericGlyphs {
    key: GlyphKey,
    table: Box<[Glyph; 128]>,
    line: NumericLine,
    baseline: f32,
}

impl TextShaper {
    pub(super) fn prepare_numeric(
        &mut self,
        key: super::LayoutKey,
        text: &str,
        style: ResolvedTextStyle<'_>,
        scale: f32,
        width: AvailableSpace,
        out: &mut Vec<PositionedGlyph>,
    ) -> Option<NumericLine> {
        if style.alignment != Alignment::Start
            || style.direction == TextDirection::Rtl
            || style.letter_spacing != 0.0
            || style.word_spacing != 0.0
            || !style.font_features.is_empty()
            || !style.decoration.line.is_empty()
            || style.font_family.len() > MAX_COUNTER_BYTES
            || style
                .locale
                .is_some_and(|locale| locale.len() > MAX_COUNTER_BYTES)
            || style.font_variations.spilled()
            || (width == AvailableSpace::MinContent && style.wraps())
        {
            return None;
        }
        let repertoire = repertoire(text)?;
        let index = self.numeric_profiles.0.iter().position(|profile| {
            // A failed proof for a larger alphabet says nothing about its subsets.
            (profile.repertoire == repertoire
                || (profile.glyphs.is_some() && profile.repertoire & repertoire == repertoire))
                && profile.scale == scale
                && profile.style.font_size == Length::Px(style.font_size)
                && profile.style.resolved(style.font_size) == style
        });
        if let Some(index) = index {
            let profile = self
                .numeric_profiles
                .0
                .remove(index)
                .expect("profile index");
            self.numeric_profiles.0.push_front(profile);
        } else {
            let glyphs = self.probe_numeric(key, repertoire, style, scale);
            if self.numeric_profiles.0.len() == MAX_PROFILES {
                self.numeric_profiles.0.pop_back();
            }
            self.numeric_profiles.0.push_front(Profile {
                style: style.to_cached(),
                repertoire,
                scale,
                glyphs,
            });
        }
        let profile = self.numeric_profiles.0.front()?.glyphs.as_ref()?;
        let glyphs = || text.bytes().map(|byte| profile.table[usize::from(byte)]);
        let mut line = profile.line;
        line.advance = glyphs().map(|glyph| glyph.advance).sum();
        line.measured.size.0 = line.advance / line.scale;
        if !line.fits(style, width) {
            return None;
        }
        let mut pen = 0.0;
        out.clear();
        // Keep room for a short counter to cross a digit boundary or add a sign or suffix.
        out.reserve(text.len().max(8));
        out.extend(glyphs().map(|glyph| {
            let x = (glyph.x + pen) / line.scale;
            pen += glyph.advance;
            PositionedGlyph {
                key: GlyphKey {
                    glyph_id: glyph.id as u16,
                    ..profile.key
                },
                x,
                y: (glyph.y + profile.baseline) / line.scale,
            }
        }));
        Some(line)
    }

    fn probe_numeric(
        &mut self,
        key: super::LayoutKey,
        repertoire: u128,
        style: ResolvedTextStyle<'_>,
        scale: f32,
    ) -> Option<NumericGlyphs> {
        let (primary, _) = self.primary_family(style)?;
        let face = swash::FontRef::from_index(primary.blob.as_ref(), primary.index as usize)?;
        let cmap = face.charmap();
        let mut bytes = SmallVec::<[u8; 24]>::from_slice(b"0123456789");
        bytes.extend(
            (b' '..=b'z').filter(|&ch| !ch.is_ascii_digit() && repertoire & (1 << ch) != 0),
        );
        // Keep every space in the middle of the probe line.
        bytes.push(b'0');
        let text = std::str::from_utf8(&bytes).ok()?;
        let mut ids = SmallVec::<[u16; 32]>::new();
        for byte in text.bytes() {
            let id = cmap.map(char::from(byte));
            if id == 0 {
                return None;
            }
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        font_proof::independent(face, &mut ids)?;

        let mut layout = std::mem::take(&mut self.probe_layout);
        self.record_reshape(key);
        self.build(&mut layout, text, None, None, style, scale);
        layout.break_all_lines(None);
        let glyphs = self.numeric_glyphs(&layout, text, style, &primary, &ids);
        self.probe_layout = layout;
        glyphs
    }

    fn numeric_glyphs(
        &mut self,
        layout: &TextLayout,
        text: &str,
        style: ResolvedTextStyle<'_>,
        primary: &QueryFont,
        ids: &[u16],
    ) -> Option<NumericGlyphs> {
        let scale = layout.scale();
        let bytes = text.as_bytes();
        let line = layout.get(0)?;
        let mut items = line.items();
        let PositionedLayoutItem::GlyphRun(run) = items.next()? else {
            return None;
        };
        let font = run.run().font();
        if layout.len() != 1
            || layout.is_rtl()
            || items.next().is_some()
            || run.offset() != 0.0
            || font.data.id() != primary.blob.id()
            || font.index != primary.index
        {
            return None;
        }
        let mut table = Box::new([Glyph::default(); 128]);
        let mut glyphs = run.glyphs();
        for (index, cluster) in run.run().clusters().enumerate() {
            let byte = usize::from(*bytes.get(index)?);
            let glyph = glyphs.next()?;
            if cluster.text_range() != (index..index + 1)
                || !ids.contains(&u16::try_from(glyph.id).ok()?)
                || glyph.advance != cluster.advance()
                || !glyph.advance.is_finite()
                || glyph.advance <= 0.0
                || (table[byte].id != 0 && table[byte] != glyph)
            {
                return None;
            }
            table[byte] = glyph;
        }
        if glyphs.next().is_some()
            || bytes.iter().any(|&byte| table[usize::from(byte)].id == 0)
            || (style.tabular_nums
                && table[b'0' as usize..=b'9' as usize]
                    .iter()
                    .any(|glyph| glyph.advance != table[b'0' as usize].advance))
        {
            return None;
        }
        let key = GlyphKey {
            font_id: self.intern(run.run()),
            glyph_id: 0,
            size_px_q4: (run.run().font_size() * 16.0).round() as u16,
        };
        let baseline = run.baseline();
        let trim = self.cap_trim(layout, text, style, Default::default());
        let block = text_block(layout, 1, trim);
        Some(NumericGlyphs {
            key,
            table,
            baseline,
            line: NumericLine {
                scale,
                advance: 0.0,
                height: layout.height() / scale,
                trim,
                measured: MeasuredText {
                    size: (0.0, block.height),
                    first_line: Some(FirstLine {
                        baseline: baseline / scale,
                        block,
                    }),
                },
            },
        })
    }
}

impl NumericProfiles {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

fn repertoire(text: &str) -> Option<u128> {
    if text.is_empty() || text.len() > MAX_COUNTER_BYTES || text.trim() != text {
        return None;
    }
    let mut seen = 0_u128;
    let mut letters = 0;
    let mut space = false;
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' => letters += 1,
            b' ' if !space => (),
            b'0'..=b'9' | b'.' | b'-' | b'+' | b':' | b'%' | b'/' | b'!' | b',' => (),
            _ => return None,
        }
        seen |= 1 << byte;
        space = byte == b' ';
    }
    (seen & DIGITS != 0 && letters <= 4).then_some(seen | DIGITS)
}
