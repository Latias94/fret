use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::value::PathId;

const WORD_BITS: usize = u64::BITS as usize;

/// Slots in the same rank occupy a consecutive range. Adjacent ranks can share a word.
/// Each upper level marks the occupied words immediately below it.
#[derive(Default)]
pub(super) struct RankedWork {
    paths: Vec<PathId>,
    words: SmallVec<[u64; 1]>,
    levels: SmallVec<[usize; 4]>,
}

impl RankedWork {
    pub(super) fn new(paths: Vec<PathId>, mut dirty: impl FnMut(usize, PathId) -> bool) -> Self {
        let mut work = Self {
            paths,
            ..Self::default()
        };
        let mut bits = work.paths.len();
        while bits != 0 {
            let words = bits.div_ceil(WORD_BITS);
            work.levels.push(work.words.len());
            work.words.resize(work.words.len() + words, 0);
            if words == 1 {
                break;
            }
            bits = words;
        }
        for bit in 0..work.paths.len() {
            if dirty(bit, work.paths[bit]) {
                work.set(bit, true);
            }
        }
        work
    }

    pub(super) fn is_empty(&self) -> bool {
        self.words.last().is_none_or(|&word| word == 0)
    }

    pub(super) fn paths(&self) -> &[PathId] {
        &self.paths
    }

    pub(super) fn set(&mut self, mut bit: usize, dirty: bool) {
        for &start in &self.levels {
            let index = bit / WORD_BITS;
            let word = &mut self.words[start + index];
            let before = *word;
            let mask = 1 << (bit % WORD_BITS);
            if dirty {
                *word |= mask;
            } else {
                *word &= !mask;
            }
            if (before == 0) == (*word == 0) {
                break;
            }
            bit = index;
        }
    }

    /// A cursor skips parked work without removing it or revisiting it during the sweep.
    pub(super) fn next(&self, mut bit: usize) -> Option<(usize, PathId)> {
        if self.is_empty() || bit >= self.paths.len() {
            return None;
        }
        for (level, &start) in self.levels.iter().enumerate() {
            let index = bit / WORD_BITS;
            let end = self
                .levels
                .get(level + 1)
                .copied()
                .unwrap_or(self.words.len());
            if start + index >= end {
                return None;
            }
            let word = self.words[start + index] & (u64::MAX << (bit % WORD_BITS));
            if word != 0 {
                bit = index * WORD_BITS + word.trailing_zeros() as usize;
                for &lower in self.levels[..level].iter().rev() {
                    bit = bit * WORD_BITS + self.words[lower + bit].trailing_zeros() as usize;
                }
                return Some((bit, self.paths[bit]));
            }
            bit = index + 1;
        }
        None
    }
}

const OPEN_FANOUT: usize = 32;

pub(super) enum DependentList {
    Inline(SmallVec<[PathId; OPEN_FANOUT]>),
    Open(FxHashSet<PathId>),
}

impl Default for DependentList {
    fn default() -> Self {
        Self::Inline(SmallVec::new())
    }
}

impl DependentList {
    pub(super) fn insert(&mut self, path: PathId) {
        match self {
            Self::Inline(inline) if !inline.contains(&path) => {
                inline.push(path);
                if inline.len() == OPEN_FANOUT {
                    let open = inline.drain(..).collect();
                    *self = Self::Open(open);
                }
            }
            Self::Inline(_) => {}
            Self::Open(open) => {
                open.insert(path);
            }
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = PathId> + '_ {
        let (inline, open): (&[_], Option<&_>) = match self {
            Self::Inline(inline) => (inline, None),
            Self::Open(open) => (&[], Some(open)),
        };
        inline.iter().chain(open.into_iter().flatten()).copied()
    }
}
