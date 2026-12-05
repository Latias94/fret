use std::collections::VecDeque;

use skrifa::{
    FontRef, GlyphId, MetadataProvider,
    instance::{NormalizedCoord, Size},
    outline::{HintingInstance, HintingMode, OutlinePen},
};
use smallvec::SmallVec;
use swash::zeno::{Point, Scratch, Verb};

use crate::FontSource;

const MAX_HINT_INSTANCES: usize = 8;
const VERTICAL_HINTS: HintingMode = HintingMode::Smooth {
    lcd_subpixel: None,
    preserve_linear_metrics: true,
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct HintKey {
    font: [u64; 2],
    size: u32,
}

#[derive(Default)]
pub(super) struct VerticalHinter {
    instances: VecDeque<(HintKey, Option<HintingInstance>)>,
    pub(super) path: OutlinePath,
    pub(super) mask: Scratch,
}

impl VerticalHinter {
    pub(super) fn draw(
        &mut self,
        source: FontSource<'_>,
        font_id: [u64; 2],
        size: f32,
        glyph: u16,
    ) -> bool {
        let Ok(font) = FontRef::from_index(source.data, source.index) else {
            return false;
        };
        let outlines = font.outline_glyphs();
        let Some(glyph) = outlines.get(GlyphId::from(glyph)) else {
            return false;
        };
        let key = HintKey {
            font: font_id,
            size: size.to_bits(),
        };
        let entry = self.instances.iter().position(|(other, _)| key == *other);
        let instance = if let Some(entry) = entry {
            self.instances
                .remove(entry)
                .and_then(|(_, instance)| instance)
        } else {
            let coords: SmallVec<[NormalizedCoord; 4]> = source
                .normalized_coords
                .iter()
                .copied()
                .map(NormalizedCoord::from_bits)
                .collect();
            let size = Size::new(size);
            match (self.instances.len() == MAX_HINT_INSTANCES)
                .then(|| self.instances.pop_front())
                .flatten()
            {
                Some((_, Some(mut instance))) => instance
                    .reconfigure(&outlines, size, coords.as_slice(), VERTICAL_HINTS)
                    .ok()
                    .map(|()| instance),
                _ => HintingInstance::new(&outlines, size, coords.as_slice(), VERTICAL_HINTS).ok(),
            }
        };
        self.path.points.clear();
        self.path.verbs.clear();
        let drawn = instance.as_ref().is_some_and(|instance| {
            instance.is_enabled() && glyph.draw(instance, &mut self.path).is_ok()
        });
        self.instances.push_back((key, instance));
        drawn
    }
}

#[derive(Default)]
pub(super) struct OutlinePath {
    pub(super) points: Vec<Point>,
    pub(super) verbs: Vec<Verb>,
}

impl OutlinePen for OutlinePath {
    fn move_to(&mut self, x: f32, y: f32) {
        self.points.push(Point::new(x, y));
        self.verbs.push(Verb::MoveTo);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.points.push(Point::new(x, y));
        self.verbs.push(Verb::LineTo);
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.points.extend([Point::new(cx, cy), Point::new(x, y)]);
        self.verbs.push(Verb::QuadTo);
    }

    fn curve_to(&mut self, cx: f32, cy: f32, dx: f32, dy: f32, x: f32, y: f32) {
        self.points
            .extend([Point::new(cx, cy), Point::new(dx, dy), Point::new(x, y)]);
        self.verbs.push(Verb::CurveTo);
    }

    fn close(&mut self) {
        self.verbs.push(Verb::Close);
    }
}
