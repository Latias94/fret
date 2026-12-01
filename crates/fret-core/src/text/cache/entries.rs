use rustc_hash::FxHashMap;

use super::{CachedTextLayout, LayoutKey};

#[derive(Default)]
struct Resident {
    layout: CachedTextLayout,
    bytes: usize,
    older: Option<LayoutKey>,
    newer: Option<LayoutKey>,
}

pub(super) struct LayoutEntries {
    items: FxHashMap<LayoutKey, Resident>,
    oldest: Option<LayoutKey>,
    newest: Option<LayoutKey>,
    budget: usize,
    bytes: usize,
    transient: Option<CachedTextLayout>,
}

impl LayoutEntries {
    pub(super) fn new(budget: usize) -> Self {
        Self {
            items: FxHashMap::default(),
            oldest: None,
            newest: None,
            budget,
            bytes: 0,
            transient: None,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.items.len()
    }

    pub(super) fn get(&self, key: impl Into<LayoutKey>) -> Option<&CachedTextLayout> {
        self.items.get(&key.into()).map(|resident| &resident.layout)
    }

    pub(super) fn begin(&mut self, key: LayoutKey) -> &mut CachedTextLayout {
        self.transient = None;
        &mut self.items.entry(key).or_default().layout
    }

    pub(super) fn finish(&mut self, key: LayoutKey) -> &CachedTextLayout {
        let resident = &self.items[&key];
        // `estimated_bytes` saturates when the shaped layout cannot fit the budget.
        let bytes = resident
            .layout
            .estimated_bytes()
            .saturating_add(size_of::<Resident>() + size_of::<LayoutKey>());
        if bytes > self.budget {
            let layout = self.remove(key).expect("entry being finished");
            return self.transient.insert(layout);
        }
        let (old_bytes, older, newer) = (resident.bytes, resident.older, resident.newer);
        if bytes == old_bytes && self.newest == Some(key) {
            return &self.items[&key].layout;
        }
        if old_bytes != 0 {
            self.unlink(older, newer);
            self.bytes -= old_bytes;
        }
        while self.bytes > self.budget - bytes {
            let oldest = self.oldest.expect("nonempty LRU");
            self.remove(oldest);
        }
        let resident = self.items.get_mut(&key).expect("entry being finished");
        resident.bytes = bytes;
        self.link_newest(key);
        self.bytes += bytes;
        &self.items[&key].layout
    }

    /// Touch a resident entry whose shape and glyph data were reused without mutation.
    pub(super) fn finish_reused(&mut self, key: LayoutKey) -> &CachedTextLayout {
        let resident = &self.items[&key];
        if resident.bytes == 0 {
            return self.finish(key);
        }
        if self.newest != Some(key) {
            let (older, newer) = (resident.older, resident.newer);
            self.unlink(older, newer);
            self.link_newest(key);
        }
        &self.items[&key].layout
    }

    fn link_newest(&mut self, key: LayoutKey) {
        let resident = self.items.get_mut(&key).expect("entry being linked");
        resident.older = self.newest;
        resident.newer = None;
        if let Some(newest) = self.newest {
            self.items.get_mut(&newest).expect("linked entry").newer = Some(key);
        } else {
            self.oldest = Some(key);
        }
        self.newest = Some(key);
    }

    pub(super) fn discard_transient(&mut self) {
        self.transient = None;
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(LayoutKey) -> bool) {
        let retired: Vec<_> = self
            .items
            .keys()
            .copied()
            .filter(|&key| !keep(key))
            .collect();
        for key in retired {
            self.remove(key);
        }
    }

    pub(super) fn remove(&mut self, key: LayoutKey) -> Option<CachedTextLayout> {
        let resident = self.items.remove(&key)?;
        if resident.bytes != 0 {
            self.unlink(resident.older, resident.newer);
            self.bytes -= resident.bytes;
        }
        Some(resident.layout)
    }

    pub(super) fn remove_node(&mut self, key: super::NodeKey) {
        self.remove(LayoutKey::Text(key));
        self.remove(LayoutKey::Placeholder(key));
    }

    fn unlink(&mut self, older: Option<LayoutKey>, newer: Option<LayoutKey>) {
        if let Some(older) = older {
            self.items.get_mut(&older).expect("linked entry").newer = newer;
        } else {
            self.oldest = newer;
        }
        if let Some(newer) = newer {
            self.items.get_mut(&newer).expect("linked entry").older = older;
        } else {
            self.newest = older;
        }
    }
}
