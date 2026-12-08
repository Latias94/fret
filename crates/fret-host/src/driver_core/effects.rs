use fret_core::{CursorIcon, UiTree};

/// A synchronous operation on the window presenting the current input or frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlatformEffect {
    ReleasePointerCapture,
    SetCursor(CursorIcon),
    /// Window-logical `[x, y, width, height]`.
    SetImeCursorArea([f64; 4]),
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

pub(crate) fn redraw_after_input(tree: &UiTree, changed: bool) -> bool {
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
}
