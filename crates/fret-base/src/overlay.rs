use fret_core::{NodeId, SeatStamp, TreeError, UiTree, behaviors::Layer};

pub use fret_core::behaviors::{DismissAttempt, DismissReason};

/// Explicit outside-press interaction policy for managed overlays in `fret-base`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverlayDismissMode {
    /// Dismisses the overlay on outside press and swallows the click so underlying
    /// controls (such as a parent dialog's Close or Delete button) are not accidentally triggered.
    SwallowOutsidePress,
    /// Dismisses the overlay on outside press while allowing the same click to activate
    /// eligible controls underneath (non-modal popovers).
    ClickThroughOutsidePress,
}

/// Tracks accepted open state separately from the lifetime of its current presentation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OverlayOpenState {
    /// Accepted open value, which can remain true while presentation is unavailable.
    pub requested_open: bool,
    /// Whether the current layer is presented.
    pub presented: bool,
}

impl OverlayOpenState {
    /// Records the accepted open value. Closing also clears the presentation flag.
    pub fn set_requested_open(&mut self, open: bool) {
        self.requested_open = open;
        self.presented &= open;
    }

    /// Marks presentation when both the accepted value and anchor allow it.
    pub fn set_presented(&mut self, anchor_available: bool) {
        self.presented = self.requested_open && anchor_available;
    }

    /// Presents a layer whose user dismissal requires a receipt.
    pub fn present(
        &mut self,
        tree: &mut UiTree,
        surface: NodeId,
        layer: Layer,
    ) -> Result<(), TreeError> {
        if self.requested_open {
            present_managed_layer(tree, surface, layer, None)?;
            self.presented = true;
        }
        Ok(())
    }

    /// Clears the presentation flag while preserving the accepted open value.
    pub fn retire(&mut self) {
        self.presented = false;
    }

    /// Resolves an explicit user gesture through the layer stack's single-use receipt.
    pub fn resolve_dismissal(
        &mut self,
        tree: &mut UiTree,
        attempt: DismissAttempt,
        accept: bool,
    ) -> bool {
        let resolved = tree.resolve_dismiss_attempt(attempt, accept && self.presented);
        if resolved && accept && self.presented {
            self.set_requested_open(false);
        }
        resolved
    }
}

/// Applies the shared Base policy for managed overlays before presenting or updating a layer.
pub(crate) fn apply_managed_layer_policy(layer: &mut Layer, mode: OverlayDismissMode) {
    layer.managed_dismissal = true;
    layer.click_through_dismiss = matches!(mode, OverlayDismissMode::ClickThroughOutsidePress);
}

pub(crate) fn present_managed_layer(
    tree: &mut UiTree,
    surface: NodeId,
    mut layer: Layer,
    opening_seat: Option<SeatStamp>,
) -> Result<(), TreeError> {
    layer.managed_dismissal = true;
    let result = if let Some(stamp) = opening_seat.filter(|&stamp| tree.is_seat_stamp_live(stamp)) {
        tree.open_layer_for_seat(surface, layer, stamp.seat)
    } else {
        tree.open_layer(surface, layer)
    };
    if matches!(result, Err(TreeError::MountOverlayLimit(_))) {
        let _ = tree.park_layer(layer.root);
    }
    result
}
