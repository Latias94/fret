//! Headless notification stacking driven by the caller's clock and hover state.

use std::{
    collections::VecDeque,
    fmt,
    num::{NonZeroUsize, ParseIntError},
    str::FromStr,
    time::Duration,
};

use fret_core::semantics::{LiveRegion, SemanticsNode, SemanticsRole};
use smol_str::SmolStr;

/// Identifies one notification within a queue, including after it becomes visible.
/// Its decimal representation round-trips through text action payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ToastId(u64);

impl fmt::Display for ToastId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl FromStr for ToastId {
    type Err = ParseIntError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.parse().map(Self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub message: SmolStr,
    /// Time spent visible and unhovered before dismissal. `None` keeps the toast until dismissed.
    pub timeout: Option<Duration>,
    pub live: LiveRegion,
}

impl Toast {
    /// Semantics for the retained node presenting this visible notification.
    pub fn semantics(&self) -> SemanticsNode {
        let role = match self.live {
            LiveRegion::Polite => SemanticsRole::Status,
            LiveRegion::Assertive => SemanticsRole::Alert,
        };
        SemanticsNode::new(role).with(|node| {
            node.label = Some(self.message.clone());
            node.live = Some(self.live);
        })
    }
}

#[derive(Debug)]
struct Entry {
    id: ToastId,
    toast: Toast,
    remaining: Option<Duration>,
    hovered: bool,
}

/// Shows a bounded number of notifications in arrival order. Pending notifications start their
/// timers when a visible position opens up.
#[derive(Debug)]
pub struct ToastQueue {
    limit: NonZeroUsize,
    visible: Vec<Entry>,
    pending: VecDeque<Entry>,
    next_id: u64,
}

impl ToastQueue {
    pub fn new(limit: NonZeroUsize) -> Self {
        Self {
            limit,
            visible: Vec::new(),
            pending: VecDeque::new(),
            next_id: 0,
        }
    }

    pub fn push(&mut self, toast: Toast) -> ToastId {
        let id = ToastId(self.next_id);
        self.next_id = self.next_id.checked_add(1).expect("toast IDs exhausted");
        let entry = Entry {
            id,
            remaining: toast.timeout,
            toast,
            hovered: false,
        };
        if self.visible.len() < self.limit.get() {
            self.visible.push(entry);
        } else {
            self.pending.push_back(entry);
        }
        id
    }

    /// Notifications to present, oldest first.
    pub fn visible(&self) -> impl ExactSizeIterator<Item = (ToastId, &Toast)> + '_ {
        self.visible.iter().map(|entry| (entry.id, &entry.toast))
    }

    /// Removes a visible or pending toast and fills a vacant position from the queue.
    #[must_use]
    pub fn dismiss(&mut self, id: ToastId) -> bool {
        if let Some(index) = self.visible.iter().position(|entry| entry.id == id) {
            self.visible.remove(index);
            self.promote();
            true
        } else if let Some(index) = self.pending.iter().position(|entry| entry.id == id) {
            self.pending.remove(index);
            true
        } else {
            false
        }
    }

    /// Updates the hover state of a visible toast. Returns whether the state changed.
    pub fn set_hovered(&mut self, id: ToastId, hovered: bool) -> bool {
        self.visible
            .iter_mut()
            .find(|entry| entry.id == id)
            .is_some_and(|entry| std::mem::replace(&mut entry.hovered, hovered) != hovered)
    }

    /// Advances timers and returns whether the visible stack changed. If a timeout opens a
    /// position during this tick, the replacement receives only the remaining elapsed time.
    pub fn tick(&mut self, mut elapsed: Duration) -> bool {
        let mut changed = false;
        while let Some(next_expiry) = self
            .visible
            .iter()
            .filter(|entry| !entry.hovered)
            .filter_map(|entry| entry.remaining)
            .min()
        {
            let step = elapsed.min(next_expiry);
            for remaining in self
                .visible
                .iter_mut()
                .filter(|entry| !entry.hovered)
                .filter_map(|entry| entry.remaining.as_mut())
            {
                *remaining -= step;
            }
            if elapsed < next_expiry {
                break;
            }
            elapsed -= step;
            self.visible
                .retain(|entry| entry.hovered || entry.remaining != Some(Duration::ZERO));
            self.promote();
            changed = true;
        }
        changed
    }

    fn promote(&mut self) {
        while self.visible.len() < self.limit.get()
            && let Some(next) = self.pending.pop_front()
        {
            self.visible.push(next);
        }
    }
}

#[cfg(test)]
#[test]
fn toast_id_round_trips_as_a_full_width_decimal() {
    let id = ToastId(u64::MAX);
    let encoded = id.to_string();
    assert_eq!(encoded, "18446744073709551615");
    assert_eq!(encoded.parse(), Ok(id));
}
