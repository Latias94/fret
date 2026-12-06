use fret_core::{
    ChangeReason, ChangeSource, CommitPolicy, NodeId, SeatId, UiTree,
    behaviors::{DismissReason, Layer},
    input::ValueEdit,
};
use fret_data::{DataStore, UiValue};

use super::{can_delegate_dismiss, delegate_dismiss, dismiss_change_reason};
use crate::{ControlState, DismissAttempt, OverlayOpenState};

/// Compatibility entry points for menus and collections until their open ports migrate.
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
            draft.set_absolute(UiValue::Bool(open));
            draft.reason = reason;
        }
    }

    pub(in crate::runtime) fn can_delegate(
        control: &ControlState,
        store: &DataStore,
        tree: &UiTree,
        content: NodeId,
    ) -> bool {
        can_delegate_dismiss(control, store, tree, content)
    }

    pub(in crate::runtime) fn dismiss_reason(reason: DismissReason) -> ChangeReason {
        dismiss_change_reason(reason)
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
        delegate_dismiss(tree, content, seat, source, attempt)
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
