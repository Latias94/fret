use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

use rustc_hash::FxHasher;

use super::{FontStyleKey, Length, ResolvedTextStyle, TextLayout, TextStyle, layout_bytes};

const MAX_SLOTS: usize = 128;
const MAX_TEXT: usize = 64;
const MIN_SLOT_BYTES: usize = 3_584;
const MAX_SLOT_BYTES: usize = 20 * 1024;

struct SharedLine {
    text: Box<str>,
    style: TextStyle,
    layout: Arc<TextLayout>,
}

/// Direct-mapped pool of immutable, width-independent public lines. The node LRU still
/// owns each node's glyphs, width probes and editor state.
/// Small budgets prioritize the node LRU until a shared slot can hold a useful shaped label.
pub(super) struct ShortLayouts {
    slots: Vec<Option<SharedLine>>,
    slot_count: usize,
    slot_budget: usize,
}

impl ShortLayouts {
    pub(super) fn new(budget: usize) -> Self {
        let minimum = minimum_slot_bytes();
        let mut slot_count = MAX_SLOTS;
        while slot_count > 0 && (budget / slot_count).min(MAX_SLOT_BYTES) <= minimum {
            slot_count >>= 1;
        }
        Self {
            slots: Vec::new(),
            slot_count,
            slot_budget: budget
                .checked_div(slot_count)
                .unwrap_or_default()
                .min(MAX_SLOT_BYTES),
        }
    }

    pub(super) fn budget(&self) -> usize {
        self.slot_budget * self.slot_count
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
        Some(hash.finish() as usize & (self.slot_count - 1))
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
        if slot >= self.slot_count
            || layout_bytes(layout) + size_of::<SharedLine>() + 3 * MAX_TEXT > self.slot_budget
        {
            return;
        }
        self.slots.resize_with(self.slot_count, || None);
        self.slots[slot] = Some(SharedLine {
            text: text.into(),
            style: style.to_cached(),
            layout: Arc::clone(layout),
        });
    }
}

fn minimum_slot_bytes() -> usize {
    MIN_SLOT_BYTES.max(size_of::<SharedLine>() + layout_bytes(&TextLayout::new()) + 3 * MAX_TEXT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_adapts_to_the_strict_per_slot_budget() {
        for (budget, slots) in [
            (0, 0),
            (52 * 1024 / 16, 0),
            (minimum_slot_bytes(), 0),
            (minimum_slot_bytes() + 1, 1),
            (7 * (minimum_slot_bytes() + 1), 4),
            (512 * 1024, 128),
            (usize::MAX, 128),
        ] {
            let pool = ShortLayouts::new(budget);
            assert_eq!(pool.slot_count, slots);
            assert!(pool.budget() <= budget);
            assert!(pool.slot_budget <= MAX_SLOT_BYTES);
            if slots != 0 {
                assert!(pool.slot_budget > minimum_slot_bytes());
            }
        }
    }

    #[test]
    fn comparison_checks_the_original_key_and_collisions_replace_only_one_slot() {
        let mut pool = ShortLayouts::new(512 * 1024);
        let style = TextStyle::default();
        let resolved = style.resolved(16.0);
        let layout = Arc::new(TextLayout::new());
        let scale = layout.scale();
        let home = pool.slot("first", resolved, scale).unwrap();
        let (mut collision, mut other) = (None, None);
        for number in 0..2048 {
            let text = number.to_string();
            let slot = pool.slot(&text, resolved, scale).unwrap();
            if slot == home {
                collision = Some(text);
            } else {
                other = Some((slot, text));
            }
            if collision.is_some() && other.is_some() {
                break;
            }
        }
        let collision = collision.unwrap();
        let (other_slot, other) = other.unwrap();
        pool.insert(home, "first", resolved, &layout);
        pool.insert(other_slot, &other, resolved, &layout);
        assert!(Arc::ptr_eq(
            &pool.get(home, "first", resolved, scale).unwrap(),
            &layout
        ));
        assert!(pool.get(home, &collision, resolved, scale).is_none());
        assert!(
            pool.get(home, "first", style.resolved(17.0), scale)
                .is_none()
        );
        assert!(pool.get(home, "first", resolved, scale + 1.0).is_none());
        pool.insert(home, &collision, resolved, &layout);
        assert!(pool.get(home, "first", resolved, scale).is_none());
        assert!(pool.get(home, &collision, resolved, scale).is_some());
        assert!(pool.get(other_slot, &other, resolved, scale).is_some());
        pool.clear();
        assert!(pool.get(home, &collision, resolved, scale).is_none());
        assert_eq!(pool.slots.capacity(), 128);
    }
}
