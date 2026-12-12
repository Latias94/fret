use rustc_hash::FxHashMap;

use super::{CachedTextLayout, LayoutKey};

struct Resident<T> {
    value: T,
    bytes: usize,
    older: Option<LayoutKey>,
    newer: Option<LayoutKey>,
}

impl<T> Resident<T> {
    fn new(value: T) -> Self {
        Self {
            value,
            bytes: 0,
            older: None,
            newer: None,
        }
    }
}

pub(super) struct Entries<T> {
    items: FxHashMap<LayoutKey, Resident<T>>,
    oldest: Option<LayoutKey>,
    newest: Option<LayoutKey>,
    budget: usize,
    bytes: usize,
    transient: Option<T>,
}

impl<T> Entries<T> {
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

    pub(super) fn budget(&self) -> usize {
        self.budget
    }

    pub(super) fn used_bytes(&self) -> usize {
        self.bytes
    }

    pub(super) fn set_budget(&mut self, budget: usize) {
        self.budget = budget;
        while self.bytes > self.budget
            && let Some(oldest) = self.oldest
        {
            self.remove(oldest);
        }
    }

    pub(super) fn clear(&mut self) {
        self.items.clear();
        self.oldest = None;
        self.newest = None;
        self.bytes = 0;
        self.transient = None;
    }

    pub(super) fn get(&self, key: LayoutKey) -> Option<&T> {
        self.items.get(&key).map(|resident| &resident.value)
    }

    pub(super) fn get_mut(&mut self, key: LayoutKey) -> Option<&mut T> {
        self.items.get_mut(&key).map(|resident| &mut resident.value)
    }

    pub(super) fn newest(&self) -> Option<&T> {
        self.get(self.newest?)
    }

    pub(super) fn just_finished(&self, key: LayoutKey) -> Option<&T> {
        self.transient.as_ref().or_else(|| self.get(key))
    }

    pub(super) fn begin(&mut self, key: LayoutKey) -> &mut T
    where
        T: Default,
    {
        self.transient = None;
        &mut self
            .items
            .entry(key)
            .or_insert_with(|| Resident::new(T::default()))
            .value
    }

    fn charged(payload_bytes: usize) -> usize {
        payload_bytes.saturating_add(size_of::<Resident<T>>() + size_of::<LayoutKey>())
    }

    pub(super) fn insert(&mut self, key: LayoutKey, value: T, payload_bytes: usize) -> bool {
        let bytes = Self::charged(payload_bytes);
        if bytes > self.budget {
            self.remove(key);
            return false;
        }
        if let Some(resident) = self.items.get_mut(&key) {
            resident.value = value;
            self.resize_entry(key, bytes);
        } else {
            self.admit(key, Resident::new(value), bytes);
        }
        true
    }

    fn admit(&mut self, key: LayoutKey, mut resident: Resident<T>, bytes: usize) {
        self.make_room(bytes);
        resident.bytes = bytes;
        self.items.insert(key, resident);
        self.link_newest(key);
        self.bytes += bytes;
    }

    fn make_room(&mut self, bytes: usize) {
        while self.bytes > self.budget - bytes
            && let Some(oldest) = self.oldest
        {
            self.remove(oldest);
        }
    }

    pub(super) fn touch(&mut self, key: LayoutKey) {
        if self.newest != Some(key)
            && let Some(resident) = self.items.get(&key)
            && resident.bytes != 0
        {
            let (older, newer) = (resident.older, resident.newer);
            self.unlink(older, newer);
            self.link_newest(key);
        }
    }

    fn resize_entry(&mut self, key: LayoutKey, bytes: usize) {
        let resident = &self.items[&key];
        let (old_bytes, older, newer) = (resident.bytes, resident.older, resident.newer);
        if bytes == old_bytes && self.newest == Some(key) {
            return;
        }
        if old_bytes != 0 {
            self.unlink(older, newer);
            self.bytes -= old_bytes;
        }
        self.make_room(bytes);
        if let Some(resident) = self.items.get_mut(&key) {
            resident.bytes = bytes;
        }
        self.link_newest(key);
        self.bytes += bytes;
    }

    fn link_newest(&mut self, key: LayoutKey) {
        let Some(resident) = self.items.get_mut(&key) else {
            return;
        };
        resident.older = self.newest;
        resident.newer = None;
        if let Some(previous) = self.newest.and_then(|key| self.items.get_mut(&key)) {
            previous.newer = Some(key);
        } else {
            self.oldest = Some(key);
        }
        self.newest = Some(key);
    }

    pub(super) fn discard_transient(&mut self) {
        self.transient = None;
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(LayoutKey) -> bool) {
        let mut next = self.oldest;
        while let Some(key) = next {
            next = self.items[&key].newer;
            if !keep(key) {
                self.remove(key);
            }
        }
    }

    pub(super) fn remove(&mut self, key: LayoutKey) -> Option<T> {
        let resident = self.items.remove(&key)?;
        if resident.bytes != 0 {
            self.unlink(resident.older, resident.newer);
            self.bytes -= resident.bytes;
        }
        Some(resident.value)
    }

    fn unlink(&mut self, older: Option<LayoutKey>, newer: Option<LayoutKey>) {
        if let Some(previous) = older.and_then(|key| self.items.get_mut(&key)) {
            previous.newer = newer;
        } else {
            self.oldest = newer;
        }
        if let Some(next) = newer.and_then(|key| self.items.get_mut(&key)) {
            next.older = older;
        } else {
            self.newest = older;
        }
    }
}

impl Entries<CachedTextLayout> {
    pub(super) fn finish(&mut self, key: LayoutKey) -> &CachedTextLayout {
        let bytes = Self::charged(self.items[&key].value.estimated_bytes());
        if bytes > self.budget {
            let layout = self.remove(key).unwrap_or_default();
            return self.transient.insert(layout);
        }
        self.resize_entry(key, bytes);
        &self.items[&key].value
    }

    /// Touch a resident entry whose shape and glyph data were reused without mutation.
    pub(super) fn finish_reused(&mut self, key: LayoutKey) -> &CachedTextLayout {
        if self.items[&key].bytes == 0 {
            return self.finish(key);
        }
        self.touch(key);
        &self.items[&key].value
    }
}
