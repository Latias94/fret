use std::{
    collections::VecDeque,
    fmt,
    sync::{Arc, Mutex, PoisonError, Weak},
};

use rustc_hash::FxHashMap;
use smol_str::SmolStr;

use crate::{NodeEligibility, NodeId, SurfaceOrigin, UiTree};

use super::{LiveRegion, SemanticsFlags};

const HISTORY_LIMIT: usize = 32;

/// A public, transient message for assistive technology.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveAnnouncement {
    /// Public text to announce after semantic publication.
    pub text: SmolStr,
    /// Priority hint for the native accessibility adapter.
    pub priority: LiveRegion,
}

#[derive(Default)]
struct History {
    position: u64,
    entries: VecDeque<LiveAnnouncement>,
}

/// An independent reader of live announcements for one presenting surface.
#[derive(Clone)]
pub struct A11yAnnouncementCursor {
    surface: SurfaceOrigin,
    position: u64,
    history: Arc<Mutex<History>>,
}

impl fmt::Debug for A11yAnnouncementCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("A11yAnnouncementCursor")
            .field("surface", &self.surface)
            .field("position", &self.position)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
pub(super) struct Announcements {
    // The last reader releases its surface's messages immediately.
    histories: Mutex<FxHashMap<NodeId, Weak<Mutex<History>>>>,
}

impl Announcements {
    fn subscribe(&self, surface: SurfaceOrigin) -> A11yAnnouncementCursor {
        let history = {
            let mut histories = self
                .histories
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            histories
                .get(&surface.root)
                .and_then(Weak::upgrade)
                .unwrap_or_else(|| {
                    histories.retain(|_, history| history.strong_count() != 0);
                    let history = Arc::new(Mutex::new(History::default()));
                    histories.insert(surface.root, Arc::downgrade(&history));
                    history
                })
        };
        let position = history
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .position;
        A11yAnnouncementCursor {
            surface,
            history,
            position,
        }
    }

    fn history(&mut self, surface: NodeId) -> Option<Arc<Mutex<History>>> {
        self.histories
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&surface)
            .and_then(Weak::upgrade)
    }

    pub(super) fn remove(&mut self, surface: NodeId) {
        let histories = self
            .histories
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        clear(
            histories
                .remove(&surface)
                .and_then(|history| history.upgrade()),
        );
    }

    pub(super) fn clear(&mut self, surface: NodeId) {
        clear(self.history(surface));
    }
}

fn clear(history: Option<Arc<Mutex<History>>>) {
    if let Some(history) = history {
        history
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .clear();
    }
}

impl A11yAnnouncementCursor {
    /// Tests for unseen messages without advancing the cursor.
    pub fn has_pending(&self, tree: &UiTree) -> bool {
        self.surface.tree == tree.id()
            && self.position
                != self
                    .history
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .position
    }

    /// Advances past unread messages and returns those still retained, in enqueue order.
    /// Older messages expire if this reader falls more than 32 messages behind on its surface.
    /// The surface must still be eligible at delivery time. A foreign tree leaves the cursor unchanged.
    pub fn pull(&mut self, tree: &UiTree) -> Vec<LiveAnnouncement> {
        if self.surface.tree != tree.id() {
            return Vec::new();
        }
        let history = self.history.lock().unwrap_or_else(PoisonError::into_inner);
        let unread = history
            .position
            .wrapping_sub(self.position)
            .min(history.entries.len() as u64);
        self.position = history.position;
        if unread == 0 || !tree.can_announce_on(self.surface.root) {
            return Vec::new();
        }
        history
            .entries
            .range(history.entries.len() - unread as usize..)
            .cloned()
            .collect()
    }
}

impl UiTree {
    /// Subscribes to future announcements for a presenting root.
    pub fn subscribe_a11y_announcements(&self, surface: NodeId) -> A11yAnnouncementCursor {
        self.a11y_changes
            .announcements
            .subscribe(self.surface_origin(surface))
    }

    /// Queues public status text for current accessibility readers of this surface.
    /// Use this for discrete events such as a completed save and supply only public text.
    /// Each reader receives its own stream, including repeated messages. Hosts publish pending
    /// announcements during their normal accessibility flush, independently of layout and paint.
    pub fn announce(&mut self, surface: NodeId, text: impl AsRef<str>, priority: LiveRegion) {
        let Some(history) = self.a11y_changes.announcements.history(surface) else {
            return;
        };
        let text = text.as_ref();
        if text.trim().is_empty() || !self.can_announce_on(surface) {
            return;
        }
        let mut history = history.lock().unwrap_or_else(PoisonError::into_inner);
        if history.entries.len() == HISTORY_LIMIT {
            history.entries.pop_front();
        }
        history.entries.push_back(LiveAnnouncement {
            text: text.into(),
            priority,
        });
        history.position = history.position.wrapping_add(1);
    }

    fn can_announce_on(&self, surface: NodeId) -> bool {
        let flags = self.semantic_flags(surface);
        NodeEligibility::projects_semantics(flags) && !flags.contains(SemanticsFlags::SECRET)
    }
}
