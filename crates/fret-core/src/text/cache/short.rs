use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

use rustc_hash::FxHasher;

use super::{FontStyleKey, Length, ResolvedTextStyle, TextLayout, TextStyle, layout_bytes};

const SLOTS: usize = 16;
const MAX_TEXT: usize = 64;
const MAX_SLOT_BYTES: usize = 20 * 1024;

struct SharedLine {
    text: Box<str>,
    style: TextStyle,
    layout: Arc<TextLayout>,
}

/// Direct-mapped ring of immutable, width-independent public lines. The node LRU still
/// owns each node's glyphs, width probes and editor state.
pub(super) struct ShortLayouts {
    slots: Vec<Option<SharedLine>>,
    slot_budget: usize,
}

impl ShortLayouts {
    pub(super) fn new(budget: usize) -> Self {
        let slot_budget = (budget / SLOTS).min(MAX_SLOT_BYTES);
        let minimum = size_of::<SharedLine>() + layout_bytes(&TextLayout::new()) + 3 * MAX_TEXT;
        Self {
            slots: Vec::new(),
            slot_budget: if slot_budget > minimum {
                slot_budget
            } else {
                0
            },
        }
    }

    pub(super) fn budget(&self) -> usize {
        self.slot_budget * SLOTS
    }

    pub(super) fn clear(&mut self) {
        self.slots.clear();
    }

    pub(super) fn slot(
        &self,
        text: &str,
        style: ResolvedTextStyle<'_>,
        scale: f32,
    ) -> Option<usize> {
        if text.is_empty()
            || text.len() > MAX_TEXT
            || text.trim() != text
            || text.chars().any(char::is_control)
            || style.font_family.len() > MAX_TEXT
            || style.locale.is_some_and(|locale| locale.len() > MAX_TEXT)
            || style.font_features.spilled()
            || style.font_variations.spilled()
            || text.len() * 256 + size_of::<SharedLine>() > self.slot_budget
        {
            return None;
        }
        // The full resolved style and the original bytes are compared on every hit.
        let mut hash = FxHasher::default();
        (FontStyleKey::new(style, scale), text).hash(&mut hash);
        Some(hash.finish() as usize % SLOTS)
    }

    pub(super) fn get(
        &self,
        slot: usize,
        text: &str,
        style: ResolvedTextStyle<'_>,
        scale: f32,
    ) -> Option<Arc<TextLayout>> {
        let line = self.slots.get(slot)?.as_ref()?;
        (line.text.as_ref() == text
            && line.layout.scale() == scale
            && line.style.font_size == Length::Px(style.font_size)
            && line.style.resolved(style.font_size) == style)
            .then(|| Arc::clone(&line.layout))
    }

    pub(super) fn insert(
        &mut self,
        slot: usize,
        text: &str,
        style: ResolvedTextStyle<'_>,
        layout: &Arc<TextLayout>,
    ) {
        if layout_bytes(layout) + size_of::<SharedLine>() + 3 * MAX_TEXT > self.slot_budget {
            return;
        }
        self.slots.resize_with(SLOTS, || None);
        self.slots[slot] = Some(SharedLine {
            text: text.into(),
            style: style.to_cached(),
            layout: Arc::clone(layout),
        });
    }
}
