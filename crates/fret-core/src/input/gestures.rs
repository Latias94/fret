use smallvec::SmallVec;

use super::{Modifiers, PointerId, Press, take_by};
use crate::{DirtyFlags, NodeId, SeatId, UiTree, behaviors::Interaction};

const CLICK_WINDOW: f64 = 0.5;

#[derive(Debug, Default)]
pub(super) struct GestureClock {
    now: f64,
    last_click: Option<Click>,
    blink_elapsed: f32,
    modifiers: Modifiers,
    inactive_windows: SmallVec<[NodeId; 2]>,
}

#[derive(Debug, Clone, Copy)]
struct Click {
    at: f64,
    surface: NodeId,
    pointer: PointerId,
    press: Press,
}

impl GestureClock {
    pub(super) fn remove_node(&mut self, id: NodeId) {
        self.inactive_windows.retain(|window| *window != id);
        if self
            .last_click
            .is_some_and(|click| click.surface == id || click.press.owner == id)
        {
            self.last_click = None;
        }
    }
}

impl UiTree {
    /// Current virtual input time in seconds, advanced by [`Self::tick_caret`].
    pub fn input_time(&self) -> f64 {
        self.input.gestures.now
    }

    /// Updates the modifiers that accompany the next pointer gesture.
    pub fn set_input_modifiers(&mut self, modifiers: Modifiers) {
        self.input.gestures.modifiers = modifiers;
        self.refresh_drag_effect();
    }

    /// Modifiers used for the current pointer gesture.
    pub fn input_modifiers(&self) -> Modifiers {
        self.input.gestures.modifiers
    }

    /// Reports whether the platform window for this surface is active. Headless surfaces start active.
    pub fn window_has_focus(&self, root: NodeId) -> bool {
        !self
            .surface_ancestors(root)
            .any(|node| self.input.gestures.inactive_windows.contains(&node))
    }

    pub(crate) fn change_window_focus(&mut self, root: NodeId, active: bool) {
        let live = self.kind(root).is_some();
        let windows = &mut self.input.gestures.inactive_windows;
        let changed = if active {
            take_by(windows, |&window| window == root).is_some()
        } else if !windows.contains(&root) && live {
            windows.push(root);
            true
        } else {
            false
        };
        if changed {
            if !active {
                self.input.gestures.modifiers = Modifiers::default();
                self.break_click_sequence_in(root);
            }
            if let Some(id) = self
                .focused()
                .filter(|&id| self.surface_ancestors(id).any(|node| node == root))
            {
                self.input.gestures.blink_elapsed = 0.0;
                self.mark_dirty(id, DirtyFlags::PAINT | DirtyFlags::A11Y);
            }
            self.mark_semantics(root);
        }
    }

    pub(super) fn new_press(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        owner: NodeId,
        point: [f32; 2],
    ) -> Press {
        let radius = self.gesture_slop(pointer);
        let shifted = self.input_modifiers().shift;
        let gestures = &mut self.input.gestures;
        let count = gestures
            .last_click
            .take()
            .filter(|click| {
                !shifted
                    && click.surface == root
                    && click.pointer == pointer
                    && click.press.owner == owner
                    && gestures.now - click.at <= CLICK_WINDOW
                    && distance(point, click.press.point) <= radius
            })
            .map_or(1, |click| click.press.count % 3 + 1);
        Press {
            point,
            owner,
            count,
            shifted,
        }
    }

    pub(super) fn finish_click(
        &mut self,
        root: NodeId,
        pointer: PointerId,
        press: Press,
        point: [f32; 2],
    ) -> bool {
        if press.shifted
            || self.input_modifiers().shift
            || distance(press.point, point) > self.gesture_slop(pointer)
        {
            return false;
        }
        let gestures = &mut self.input.gestures;
        gestures.last_click = Some(Click {
            at: gestures.now,
            surface: root,
            pointer,
            press,
        });
        press.count == 2
    }

    pub(crate) fn break_click_sequence_in(&mut self, root: NodeId) {
        if self
            .input
            .gestures
            .last_click
            .is_some_and(|click| click.surface == root || self.is_within(click.press.owner, root))
        {
            self.input.gestures.last_click = None;
        }
    }

    /// Advances the virtual click and caret clock in seconds. Returns whether the caret changed visibility.
    pub fn tick_caret(&mut self, dt: f32) -> bool {
        if !dt.is_finite() || dt <= 0.0 {
            return false;
        }
        self.input.gestures.now += f64::from(dt);
        let Some((root, id)) = self.blink_target() else {
            return false;
        };
        let Some(half_period) = self.caret_half_period(id) else {
            return false;
        };
        if !self.window_has_focus(root) {
            return false;
        }
        let before = self.caret_is_visible(root, id);
        let elapsed = &mut self.input.gestures.blink_elapsed;
        *elapsed = (*elapsed + dt % (2.0 * half_period)) % (2.0 * half_period);
        let changed = self.caret_is_visible(root, id) != before;
        if changed {
            self.mark_dirty(id, DirtyFlags::PAINT);
        }
        changed
    }

    /// Returns the delay until the next caret blink for a host's on-demand redraw scheduler.
    pub fn caret_redraw_after(&self, root: NodeId) -> Option<f32> {
        let (surface, id) = self.blink_target()?;
        let half_period = self.caret_half_period(id)?;
        (surface == root && self.window_has_focus(root))
            .then(|| half_period - self.input.gestures.blink_elapsed % half_period)
    }

    pub(crate) fn reset_caret_blink(&mut self, id: NodeId) {
        if self.focused() == Some(id) {
            let elapsed = std::mem::take(&mut self.input.gestures.blink_elapsed);
            if elapsed != 0.0 {
                self.mark_dirty(id, DirtyFlags::PAINT);
            }
        }
    }

    pub(crate) fn caret_is_visible(&self, root: NodeId, id: NodeId) -> bool {
        self.window_has_focus(root)
            && self.blink_target() == Some((root, id))
            && self
                .caret_half_period(id)
                .is_none_or(|half_period| self.input.gestures.blink_elapsed < half_period)
    }

    fn caret_half_period(&self, id: NodeId) -> Option<f32> {
        if self.reduced_motion() {
            return None;
        }
        let millis = self
            .text_edit(id)?
            .config()
            .unwrap_or_default()
            .caret_blink_interval_ms?;
        (millis != 0).then_some(millis as f32 / 1000.0)
    }

    fn blink_target(&self) -> Option<(NodeId, NodeId)> {
        let id = self.focused()?;
        let root = self.focus_surface(SeatId::PRIMARY)?;
        let edit = self.selection_edit(id)?;
        (self.can_interact_in(root, id, Interaction::Read)
            && edit.selection().is_empty()
            && (edit.is_editing() || edit.config().is_some()))
        .then_some((root, id))
    }
}

fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}
