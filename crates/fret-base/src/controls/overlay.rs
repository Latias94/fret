use fret_core::{
    ChangeReason, ChangeSource, CommitPolicy, EventKind, NodeId, SeatId, UiTree,
    behaviors::{DismissReason, Layer},
    input::ValueEdit,
};
use fret_data::{DataStore, UiValue};

use crate::{ControlState, DismissAttempt, OverlayOpenState};

/// Shared policy for the open port and the lifetime of a managed presentation.
#[derive(Debug, Clone, Copy)]
pub(in crate::runtime) struct ControlledOverlay;

impl ControlledOverlay {
    pub(in crate::runtime) fn can_propose(control: &ControlState, store: &DataStore) -> bool {
        control.writable() && !control.port.is_secret(store)
    }

    pub(in crate::runtime) fn stage_open(
        control: &mut ControlState,
        open: bool,
        reason: fret_core::ChangeReason,
    ) {
        if let Some(draft) = control.draft.as_mut() {
            draft.reason = reason;
            draft.value = UiValue::Bool(open);
            draft.mode = fret_core::EditMode::Absolute(draft.value.clone());
        }
    }

    pub(in crate::runtime) fn has_delegate(tree: &UiTree, content: NodeId) -> bool {
        tree.has_node_event(content, &EventKind::Dismiss)
    }

    pub(in crate::runtime) fn can_delegate(
        control: &ControlState,
        store: &DataStore,
        tree: &UiTree,
        content: NodeId,
    ) -> bool {
        !control.writable() && !control.port.is_secret(store) && Self::has_delegate(tree, content)
    }

    pub(in crate::runtime) fn dismiss_reason(reason: DismissReason) -> ChangeReason {
        match reason {
            DismissReason::Backdrop => ChangeReason::OutsidePress,
            DismissReason::Escape => ChangeReason::Escape,
            DismissReason::Blur => ChangeReason::Blur,
            DismissReason::Wheel => ChangeReason::Wheel,
        }
    }

    pub(in crate::runtime) fn menu_trigger(
        layer: &mut Layer,
        dropdown: bool,
        trigger: Option<NodeId>,
    ) {
        layer.toggle_opener = dropdown && trigger.is_some() && trigger == layer.anchor;
    }

    pub(in crate::runtime) fn delegate(
        tree: &mut UiTree,
        content: NodeId,
        seat: SeatId,
        source: fret_core::ChangeSource,
        attempt: Option<DismissAttempt>,
    ) -> bool {
        if attempt.is_some_and(|attempt| !tree.resolve_dismiss_attempt(attempt, false)) {
            return false;
        }
        tree.trigger_for_seat(content, &EventKind::Dismiss, source, seat)
    }

    pub(in crate::runtime) fn present(
        state: &mut OverlayOpenState,
        tree: &mut UiTree,
        surface: NodeId,
        layer: Layer,
    ) -> bool {
        state.present(tree, surface, layer).is_ok()
    }

    pub(in crate::runtime) fn request_bound_open(
        tree: &mut UiTree,
        root: NodeId,
        surface: NodeId,
        seat: SeatId,
        open: bool,
        source: ChangeSource,
        trigger: CommitPolicy,
    ) -> bool {
        tree.with_input_origin(surface, seat, |tree| {
            tree.edit_bound_value(
                root,
                "open",
                ValueEdit {
                    mode: fret_core::EditMode::Absolute(UiValue::Bool(open)),
                    phase: fret_core::EditPhase::Commit,
                    trigger,
                    source_kind: source,
                },
            )
        })
    }

    pub(in crate::runtime) fn retire(
        tree: &mut UiTree,
        content: NodeId,
        immediately: bool,
    ) -> bool {
        // Core retires the layer's wheel owner together with its input route, even
        // when the exiting presentation remains in the paint order.
        if immediately {
            tree.close_layer(content)
        } else {
            tree.retire_layer(content)
        }
    }
}
