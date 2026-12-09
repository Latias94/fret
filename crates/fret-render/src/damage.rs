//! Bounded damage rectangles and buffer-age tracking.

use crate::Rect;

const MAX_RECTS: usize = 3;

#[doc(hidden)]
mod public_boundary_contracts {
    //! The public rectangle limit is [`DamageRegion::MAX_RECTS`](super::DamageRegion::MAX_RECTS).
    //!
    //! ```compile_fail,E0603
    //! use fret_render::damage::MAX_RECTS;
    //! ```
}

/// A conservative union of disjoint rectangles in one coordinate space.
///
/// Use logical pixels with a draw list, or physical pixels when tracking a
/// presenter buffer. Round outward when converting from logical to physical.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DamageRegion {
    rects: [Rect; MAX_RECTS],
    len: u8,
}

impl DamageRegion {
    /// Maximum number of finite rectangles in one region.
    pub const MAX_RECTS: usize = MAX_RECTS;
    /// No damage.
    pub const EMPTY: Self = Self {
        rects: [Rect::new(0.0, 0.0, 0.0, 0.0); MAX_RECTS],
        len: 0,
    };
    /// All pixels of the target, regardless of its extent.
    pub const FULL: Self = Self {
        len: MAX_RECTS as u8 + 1,
        ..Self::EMPTY
    };

    /// Includes a rectangle, merging rectangles as needed to keep the region bounded.
    pub fn add(&mut self, rect: Rect) {
        if self.is_full() || !(rect.width > 0.0 && rect.height > 0.0) {
            return;
        }
        if ![rect.x, rect.y, right(rect), bottom(rect)]
            .into_iter()
            .all(f32::is_finite)
        {
            *self = Self::FULL;
            return;
        }
        if right(rect) <= rect.x || bottom(rect) <= rect.y {
            return;
        }
        let mut rects = [Rect::default(); MAX_RECTS + 1];
        let count = usize::from(self.len);
        rects[..count].copy_from_slice(&self.rects[..count]);
        rects[count] = rect;
        let mut len = count + 1;
        loop {
            let mut pair = None;
            let mut min_growth = f64::INFINITY;
            'pairs: for first in 0..len {
                for second in first + 1..len {
                    let (a, b) = (rects[first], rects[second]);
                    if a.intersection(b).is_some() {
                        pair = Some((first, second));
                        break 'pairs;
                    }
                    if len > MAX_RECTS {
                        let ([left, top], [right, bottom]) = enclosing_edges(a, b);
                        let growth = (right - left) * (bottom - top) - area(a) - area(b);
                        if growth < min_growth {
                            min_growth = growth;
                            pair = Some((first, second));
                        }
                    }
                }
            }
            let Some((first, second)) = pair else {
                break;
            };
            let (min, max) = enclosing_edges(rects[first], rects[second]);
            let Some(combined) = Rect::enclosing(min, max) else {
                *self = Self::FULL;
                return;
            };
            rects[first] = combined;
            rects.copy_within(second + 1..len, second);
            len -= 1;
        }
        *self = Self::EMPTY;
        self.rects[..len].copy_from_slice(&rects[..len]);
        self.len = len as u8;
    }

    /// Includes all damage in `other`.
    pub fn merge(&mut self, other: Self) {
        if other.is_full() {
            *self = Self::FULL;
        } else {
            for rect in other.iter() {
                self.add(rect);
            }
        }
    }

    /// Iterates finite rectangles. Resolve `FULL` with [`Self::clip_to_bounds`] first.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = Rect> + '_ {
        self.rects[..if self.is_full() {
            0
        } else {
            usize::from(self.len)
        }]
            .iter()
            .copied()
    }

    /// Reports whether the region contains no damage.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Reports whether the region denotes full damage.
    pub const fn is_full(&self) -> bool {
        self.len > MAX_RECTS as u8
    }

    /// The area of the union, or infinity for `FULL` before clipping to a target.
    pub fn area(&self) -> f64 {
        if self.is_full() {
            f64::INFINITY
        } else {
            self.iter().map(area).sum()
        }
    }

    /// Intersects the region with the target bounds, resolving full damage to those bounds.
    #[must_use]
    pub fn clip_to_bounds(self, bounds: Rect) -> Self {
        let mut result = Self::EMPTY;
        if let Some(bounds) = bounds.intersection(bounds) {
            if self.is_full() {
                result.add(bounds);
            } else {
                for rect in self.iter().filter_map(|rect| rect.intersection(bounds)) {
                    result.add(rect);
                }
            }
        }
        result
    }
}

impl Default for DamageRegion {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl From<Rect> for DamageRegion {
    fn from(rect: Rect) -> Self {
        let mut region = Self::EMPTY;
        region.add(rect);
        region
    }
}

fn right(rect: Rect) -> f32 {
    rect.x + rect.width
}

fn bottom(rect: Rect) -> f32 {
    rect.y + rect.height
}

fn area(rect: Rect) -> f64 {
    (f64::from(right(rect)) - f64::from(rect.x)) * (f64::from(bottom(rect)) - f64::from(rect.y))
}

fn enclosing_edges(a: Rect, b: Rect) -> ([f64; 2], [f64; 2]) {
    (
        [a.x.min(b.x), a.y.min(b.y)].map(f64::from),
        [right(a).max(right(b)), bottom(a).max(bottom(b))].map(f64::from),
    )
}

/// A fixed-size record of damage from the last `N` successful presentations.
#[derive(Debug, Clone)]
pub struct DamageHistory<const N: usize> {
    frames: [DamageRegion; N],
    head: usize,
    len: usize,
}

impl<const N: usize> DamageHistory<N> {
    /// Creates a history with no recorded presentations.
    pub const fn new() -> Self {
        Self {
            frames: [DamageRegion::EMPTY; N],
            head: 0,
            len: 0,
        }
    }

    /// Buffers of age 1 contain the last presented frame. Age 0 denotes an
    /// uninitialized buffer. An age older than the retained history redraws fully.
    pub fn damage_for_age(&self, mut current: DamageRegion, age: usize) -> DamageRegion {
        let Some(previous) = age.checked_sub(1).filter(|&age| age <= self.len) else {
            return DamageRegion::FULL;
        };
        let mut next = self.head;
        for _ in 0..previous {
            next = if next == 0 { N - 1 } else { next - 1 };
            current.merge(self.frames[next]);
        }
        current
    }

    /// Records the frame's own damage after presentation succeeds.
    pub fn record(&mut self, damage: DamageRegion) {
        if let Some(slot) = self.frames.get_mut(self.head) {
            *slot = damage;
            self.head = (self.head + 1) % N;
            self.len = (self.len + 1).min(N);
        }
    }

    /// Invalidates history when the surface is recreated or resized.
    pub fn clear(&mut self) {
        self.len = 0;
    }
}

impl<const N: usize> Default for DamageHistory<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32) -> Rect {
        Rect::new(x, y, 4.0, 4.0)
    }

    #[test]
    fn joins_overlaps_transitively_and_uses_minimum_growth_on_overflow() {
        let mut damage = DamageRegion::EMPTY;
        for rect in [
            rect(0.0, 0.0),
            rect(15.0, 0.0),
            rect(15.0, 6.0),
            rect(60.0, 0.0),
        ] {
            damage.add(rect);
        }
        assert_eq!(
            damage.iter().collect::<Vec<_>>(),
            [
                rect(0.0, 0.0),
                Rect::new(15.0, 0.0, 4.0, 10.0),
                rect(60.0, 0.0)
            ]
        );
        assert_eq!(damage.area(), 72.0);
        damage.add(Rect::new(3.0, 3.0, 15.0, 2.0));
        assert_eq!(
            damage.iter().collect::<Vec<_>>(),
            [Rect::new(0.0, 0.0, 19.0, 10.0), rect(60.0, 0.0)]
        );
        assert_eq!(
            damage.clip_to_bounds(Rect::new(1.0, 1.0, 4.0, 4.0)).area(),
            16.0
        );
        assert_eq!(
            DamageRegion::FULL.clip_to_bounds(rect(0.0, 0.0)).area(),
            16.0
        );
    }

    #[test]
    fn buffer_ages_use_only_frames_since_the_last_use() {
        let mut history = DamageHistory::<2>::new();
        let region = |x| DamageRegion::from(rect(x, 0.0));
        assert!(history.damage_for_age(region(10.0), 2).is_full());
        for x in [0.0, 10.0, 20.0] {
            history.record(region(x));
        }
        let current = region(30.0);
        assert_eq!(history.damage_for_age(current, 1), current);
        assert_eq!(history.damage_for_age(current, 2).area(), 32.0);
        assert_eq!(history.damage_for_age(current, 3).area(), 48.0);
        assert!(history.damage_for_age(current, 0).is_full());
        assert!(history.damage_for_age(current, 4).is_full());
        history.clear();
        assert!(history.damage_for_age(current, 2).is_full());
        let mut no_history = DamageHistory::<0>::new();
        no_history.record(current);
        assert_eq!(no_history.damage_for_age(current, 1), current);
    }
}
