#![warn(missing_docs)]

use fret_base::BaseRuntime;
use fret_core::{CursorIcon, NodeId, SurfaceWakeDemand, UiTree, WakeDemand};
use fret_data::DataStore;

/// A synchronous operation on the window presenting the current input or frame.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum PlatformEffect {
    /// Release the current platform pointer capture.
    ReleasePointerCapture,
    /// Apply the cursor selected by hit testing and input handling.
    SetCursor(CursorIcon),
    /// Window-logical `[x, y, width, height]`.
    SetImeCursorArea([f64; 4]),
    /// Schedule a presentation on the current surface.
    RequestRedraw,
}

/// Per-turn platform results. Release runs first and presentation is requested last.
#[derive(Debug, Clone, Copy, Default)]
pub struct PlatformEffects([Option<PlatformEffect>; 4]);

impl IntoIterator for PlatformEffects {
    type Item = PlatformEffect;
    type IntoIter = std::iter::Flatten<std::array::IntoIter<Option<PlatformEffect>, 4>>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter().flatten()
    }
}

impl super::HostSessionDriver {
    /// Combines retained UI, layout feedback, and controller timers for one presenting root.
    pub fn wake_demand(
        tree: &UiTree,
        store: &DataStore,
        controls: &BaseRuntime,
        root: NodeId,
        monotonic_ns: u64,
    ) -> SurfaceWakeDemand {
        let mut wake = tree.surface_wake_demand(root, monotonic_ns);
        if tree.kind(root).is_some() && store.has_pending_layout_feedback(tree, root) {
            wake.demand = WakeDemand::ContinuousFrame;
        } else {
            wake.demand = wake.demand.combine(
                controls
                    .surface_timer_wake_demand(tree, root, monotonic_ns)
                    .demand,
            );
        }
        wake
    }

    /// Whether this wake admits a frame at the supplied time. A parked surface can still
    /// process input or semantics. An invalidation supplies an immediate one-shot deadline.
    pub fn should_present(demand: WakeDemand, monotonic_ns: u64) -> bool {
        match demand {
            WakeDemand::Parked => false,
            WakeDemand::ContinuousFrame => true,
            WakeDemand::OneShotDeadline { deadline_ns } => monotonic_ns >= deadline_ns,
        }
    }

    /// Requests presentation if the wake demand admits a frame at the supplied time.
    pub fn frame_effects(demand: WakeDemand, monotonic_ns: u64) -> PlatformEffects {
        Self::platform_effects(
            None,
            None,
            Self::should_present(demand, monotonic_ns),
            false,
        )
    }

    /// Settles cursor and redraw requests from normalized input and the updated UI.
    pub fn input_effects(
        tree: &UiTree,
        previous_cursor: CursorIcon,
        cursor: CursorIcon,
        changed: bool,
    ) -> PlatformEffects {
        let cursor = (previous_cursor != cursor).then_some(cursor);
        Self::platform_effects(
            cursor,
            None,
            redraw_after_input(tree, changed || cursor.is_some()),
            false,
        )
    }

    /// Packs a turn's platform operations in the order the shell should apply them.
    pub fn platform_effects(
        cursor: Option<CursorIcon>,
        ime_cursor_area: Option<[f64; 4]>,
        redraw: bool,
        release_pointer_capture: bool,
    ) -> PlatformEffects {
        PlatformEffects([
            release_pointer_capture.then_some(PlatformEffect::ReleasePointerCapture),
            cursor.map(PlatformEffect::SetCursor),
            ime_cursor_area.map(PlatformEffect::SetImeCursorArea),
            redraw.then_some(PlatformEffect::RequestRedraw),
        ])
    }
}

/// Whether input processing or pending retained work requires a redraw.
pub fn redraw_after_input(tree: &UiTree, changed: bool) -> bool {
    changed
        || tree.has_dirty_visuals()
        || tree.has_active_animations()
        || tree.has_anim_frame_request()
        || tree.has_input_output()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HostSessionDriver;

    #[test]
    fn one_turn_releases_capture_and_updates_geometry_before_redraw() {
        let area = [4.0, 6.0, 1.0, 9.0];
        let effects =
            HostSessionDriver::platform_effects(Some(CursorIcon::Text), Some(area), true, true);
        assert!(effects.into_iter().eq([
            PlatformEffect::ReleasePointerCapture,
            PlatformEffect::SetCursor(CursorIcon::Text),
            PlatformEffect::SetImeCursorArea(area),
            PlatformEffect::RequestRedraw,
        ]));
        assert!(
            HostSessionDriver::platform_effects(None, None, false, false)
                .into_iter()
                .next()
                .is_none()
        );
    }

    #[test]
    fn parked_and_future_deadlines_issue_no_redraw_effects() {
        let frame = |demand, now| {
            HostSessionDriver::frame_effects(demand, now)
                .into_iter()
                .next()
        };
        for now in 0..240 {
            assert_eq!(frame(WakeDemand::Parked, now), None);
        }
        let wake = WakeDemand::OneShotDeadline { deadline_ns: 10 };
        assert_eq!(frame(wake, 9), None);
        assert_eq!(frame(wake, 10), Some(PlatformEffect::RequestRedraw));
        assert_eq!(
            frame(WakeDemand::ContinuousFrame, 0),
            Some(PlatformEffect::RequestRedraw)
        );
    }
}
