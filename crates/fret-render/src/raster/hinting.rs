use std::collections::VecDeque;

use super::outline::OutlinePath;
use skrifa::{
    GlyphId,
    instance::{LocationRef, Size},
    outline::{HintingInstance, HintingMode, OutlineGlyphCollection},
};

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
}

impl VerticalHinter {
    pub(super) fn draw(
        &mut self,
        outlines: &OutlineGlyphCollection<'_>,
        coords: LocationRef<'_>,
        font_id: [u64; 2],
        size: f32,
        glyph: GlyphId,
    ) -> bool {
        let Some(glyph) = outlines.get(glyph) else {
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
            let size = Size::new(size);
            match (self.instances.len() == MAX_HINT_INSTANCES)
                .then(|| self.instances.pop_front())
                .flatten()
            {
                Some((_, Some(mut instance))) => instance
                    .reconfigure(outlines, size, coords, VERTICAL_HINTS)
                    .ok()
                    .map(|()| instance),
                _ => HintingInstance::new(outlines, size, coords, VERTICAL_HINTS).ok(),
            }
        };
        let drawn = instance.as_ref().is_some_and(|instance| {
            instance.is_enabled() && self.path.draw(&glyph, instance.into())
        });
        self.instances.push_back((key, instance));
        drawn
    }
}
