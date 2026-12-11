//! Building blocks for pure state transitions with explicit, ordered effects.

/// Identifies the attempt that owns a timer or a pending reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Attempt(u32);

/// Issues attempt tokens local to one state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seq(u32);

impl Seq {
    /// Issues a fresh token. Tokens repeat after 2³² attempts.
    pub fn issue(&mut self) -> Attempt {
        self.0 = self.0.wrapping_add(1);
        Attempt(self.0)
    }
}

/// Ordered effects of a state transition. The first two effects fit inline.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Effects<E> {
    /// The transition has no effects.
    #[default]
    None,
    /// The transition has one effect.
    One(E),
    /// The transition has two effects, in delivery order.
    Two(E, E),
    /// Heap-backed storage for longer sequences.
    Many(Vec<E>),
}

impl<E> Effects<E> {
    /// Appends an effect after all previously queued effects.
    pub fn push(&mut self, effect: E) {
        *self = match std::mem::take(self) {
            Self::None => Self::One(effect),
            Self::One(first) => Self::Two(first, effect),
            Self::Two(first, second) => Self::Many(vec![first, second, effect]),
            Self::Many(mut effects) => {
                effects.push(effect);
                Self::Many(effects)
            }
        };
    }
}

impl<E> IntoIterator for Effects<E> {
    type Item = E;
    type IntoIter = EffectIter<E>;

    fn into_iter(self) -> Self::IntoIter {
        match self {
            Self::None => EffectIter::Inline([None, None]),
            Self::One(first) => EffectIter::Inline([Some(first), None]),
            Self::Two(first, second) => EffectIter::Inline([Some(first), Some(second)]),
            Self::Many(effects) => EffectIter::Heap(effects.into_iter()),
        }
    }
}

/// Consuming iterator over a transition's effects in delivery order.
#[derive(Debug)]
pub enum EffectIter<E> {
    /// Effects stored directly in the iterator.
    Inline([Option<E>; 2]),
    /// Effects stored in a heap buffer.
    Heap(std::vec::IntoIter<E>),
}

impl<E> Iterator for EffectIter<E> {
    type Item = E;

    fn next(&mut self) -> Option<E> {
        match self {
            Self::Inline([first, second]) => first.take().or_else(|| second.take()),
            Self::Heap(effects) => effects.next(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_transitions_keep_their_effects_inline_and_ordered() {
        let allocations = allocation_counter::measure(|| {
            let mut effects = Effects::default();
            effects.push(1);
            effects.push(2);
            assert!(effects.into_iter().eq([1, 2]));
        });
        assert_eq!(allocations.bytes_total, 0);

        let mut effects = Effects::Two(1, 2);
        effects.push(3);
        effects.push(4);
        assert!(effects.into_iter().eq([1, 2, 3, 4]));
    }
}
