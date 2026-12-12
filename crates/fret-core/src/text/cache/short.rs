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
    bytes: usize,
    touched: bool,
}

/// Direct-mapped pool of immutable, width-independent public lines. The node LRU still
/// owns each node's glyphs, width probes and editor state.
/// Small budgets prioritize the node LRU until a shared slot can hold a useful shaped label.
pub(super) struct ShortLayouts {
    slots: Vec<Option<SharedLine>>,
    slot_count: usize,
    total_budget: usize,
    used_bytes: usize,
    hand: usize,
}

impl ShortLayouts {
    pub(super) fn new(budget: usize) -> Self {
        let minimum = minimum_slot_bytes();
        let mut slot_count = MAX_SLOTS;
        while slot_count > 0 && budget / slot_count <= minimum {
            slot_count >>= 1;
        }
        Self {
            slots: Vec::new(),
            slot_count,
            total_budget: if slot_count == 0 { 0 } else { budget },
            used_bytes: 0,
            hand: 0,
        }
    }

    pub(super) fn budget(&self) -> usize {
        self.total_budget
    }

    fn payload_budget(&self) -> usize {
        self.total_budget - self.slot_count * size_of::<Option<SharedLine>>()
    }

    fn entry_limit(&self) -> usize {
        self.payload_budget()
            .min(MAX_SLOT_BYTES - size_of::<Option<SharedLine>>())
    }

    pub(super) fn clear(&mut self) {
        self.slots.clear();
        self.used_bytes = 0;
        self.hand = 0;
    }

    pub(super) fn slot(
        &self,
        text: &str,
        style: ResolvedTextStyle<'_>,
        scale: f32,
    ) -> Option<usize> {
        if self.slot_count == 0
            || text.is_empty()
            || text.len() > MAX_TEXT
            || text.trim() != text
            || text.chars().any(char::is_control)
            || style.font_family.len() > MAX_TEXT
            || style.locale.is_some_and(|locale| locale.len() > MAX_TEXT)
            || style.font_features.spilled()
            || style.font_variations.spilled()
            || text.len() * 256 > self.entry_limit()
        {
            return None;
        }
        // The full resolved style and the original bytes are compared on every hit.
        let mut hash = FxHasher::default();
        (FontStyleKey::new(style, scale), text).hash(&mut hash);
        Some(hash.finish() as usize & (self.slot_count - 1))
    }

    pub(super) fn get(
        &mut self,
        slot: usize,
        text: &str,
        style: ResolvedTextStyle<'_>,
        scale: f32,
    ) -> Option<Arc<TextLayout>> {
        let line = self.slots.get_mut(slot)?.as_mut()?;
        (line.text.as_ref() == text
            && line.layout.scale() == scale
            && line.style.font_size == Length::Px(style.font_size)
            && line.style.resolved(style.font_size) == style)
            .then(|| {
                line.touched = true;
                Arc::clone(&line.layout)
            })
    }

    pub(super) fn insert(
        &mut self,
        slot: usize,
        text: &str,
        style: ResolvedTextStyle<'_>,
        layout: &Arc<TextLayout>,
    ) {
        let bytes = layout_bytes(layout).saturating_add(3 * MAX_TEXT);
        if slot >= self.slot_count || bytes > self.entry_limit() {
            return;
        }
        self.slots.reserve_exact(self.slot_count - self.slots.len());
        self.slots.resize_with(self.slot_count, || None);
        self.remove(slot);
        let remaining = self.payload_budget() - bytes;
        while self.used_bytes > remaining {
            let candidate = self.hand;
            self.hand = (self.hand + 1) & (self.slot_count - 1);
            if self.slots[candidate]
                .as_mut()
                .is_some_and(|line| !std::mem::take(&mut line.touched))
            {
                self.remove(candidate);
            }
        }
        self.slots[slot] = Some(SharedLine {
            text: text.into(),
            style: style.to_cached(),
            layout: Arc::clone(layout),
            bytes,
            touched: true,
        });
        self.used_bytes += bytes;
    }

    fn remove(&mut self, slot: usize) {
        if let Some(line) = self.slots[slot].take() {
            self.used_bytes -= line.bytes;
        }
    }
}

fn minimum_slot_bytes() -> usize {
    MIN_SLOT_BYTES
        .max(size_of::<Option<SharedLine>>() + layout_bytes(&TextLayout::new()) + 3 * MAX_TEXT)
}

#[cfg(test)]
mod tests {
    use super::super::{DEFAULT_LAYOUT_BUDGET, TextLayoutCache};
    use super::*;

    #[test]
    fn capacity_adapts_without_rounding_down_the_enabled_budget() {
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
            assert_eq!(pool.budget(), if slots == 0 { 0 } else { budget });
            assert!(pool.entry_limit() <= MAX_SLOT_BYTES);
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
        assert_eq!(pool.used_bytes, 0);
        assert_eq!(pool.slots.capacity(), 128);
    }

    fn shaped(
        cache: &mut TextLayoutCache,
        text: &str,
        style: ResolvedTextStyle<'_>,
    ) -> Arc<TextLayout> {
        let mut layout = TextLayout::new();
        cache
            .shaper
            .build(&mut layout, text, None, None, style, 1.0);
        layout.break_all_lines(None);
        assert_eq!(layout.len(), 1);
        Arc::new(layout)
    }

    #[test]
    fn all_default_slots_share_shaped_labels_including_16_32_and_60_byte_labels() {
        let mut cache = TextLayoutCache::new();
        assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
        let mut pool = std::mem::replace(&mut cache.shaper.short_layouts, ShortLayouts::new(0));
        assert_eq!(pool.budget(), DEFAULT_LAYOUT_BUDGET / 16);
        let style = TextStyle::default();
        let style = style.resolved(16.0);
        let mut labels = [const { None }; MAX_SLOTS];
        for len in [16, 32, 60, 4] {
            for index in 0..4096 {
                let label = format!("t{index:0>width$x}", width = len - 1);
                assert_eq!(label.len(), len);
                let slot = pool.slot(&label, style, 1.0).unwrap();
                if labels[slot].is_none() {
                    let layout = shaped(&mut cache, &label, style);
                    pool.insert(slot, &label, style, &layout);
                    labels[slot] = Some((label, layout));
                    if len != 4 {
                        break;
                    }
                }
            }
        }
        assert!(pool.used_bytes <= pool.payload_budget());
        for (slot, label) in labels.iter().enumerate() {
            let (text, layout) = label.as_ref().unwrap();
            assert!(Arc::ptr_eq(
                &pool.get(slot, text, style, 1.0).unwrap(),
                layout
            ));
        }
    }

    #[test]
    fn small_budget_evicts_under_byte_pressure_but_keeps_an_entry_after_oversized_insert() {
        let mut cache = TextLayoutCache::new();
        assert_eq!(cache.register_font_bytes(font_test_data::AHEM), 1);
        let mut pool = ShortLayouts::new(2 * (minimum_slot_bytes() + 1));
        assert_eq!(pool.slot_count, 2);
        let style = TextStyle::default();
        let style = style.resolved(16.0);
        let first = "abcdefghijklmnopqrst";
        let first_slot = pool.slot(first, style, 1.0).unwrap();
        let second = (0..100)
            .map(|index| format!("abcdefghijklmnopqr{index:02}"))
            .find(|text| pool.slot(text, style, 1.0) != Some(first_slot))
            .unwrap();
        let second_slot = pool.slot(&second, style, 1.0).unwrap();
        let first_layout = shaped(&mut cache, first, style);
        let second_layout = shaped(&mut cache, &second, style);
        pool.insert(first_slot, first, style, &first_layout);
        assert!(pool.get(first_slot, first, style, 1.0).is_some());
        pool.insert(second_slot, &second, style, &second_layout);
        assert!(pool.get(first_slot, first, style, 1.0).is_none());
        assert!(pool.get(second_slot, &second, style, 1.0).is_some());
        assert!(pool.used_bytes <= pool.payload_budget());

        let oversized = "s".repeat(60);
        let layout = shaped(&mut cache, &oversized, style);
        assert!(pool.slot(&oversized, style, 1.0).is_none());
        pool.insert(second_slot, &oversized, style, &layout);
        assert!(pool.get(second_slot, &second, style, 1.0).is_some());
    }
}
