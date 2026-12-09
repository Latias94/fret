use fret_core::{
    GestureId, InputDeviceId, InputEvent, KeyCode, NodeId, OccupantId, PointerButton, PointerId,
    SeatId, SeatStamp, TransactionId, UiTree,
    behaviors::Interaction,
    input::{
        ArenaCandidateId, CandidateState, DragAxis, GestureSpec, PointerCapture, PointerLockCursor,
        SequencePhase, arena::AxisDragOptions,
    },
};

use crate::{BaseRuntime, ControlId};

type PointerContact = (InputDeviceId, PointerId);

/// Input routing evidence used by the lease after Core dispatch.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PointerRoute<'a> {
    pub(crate) surface: NodeId,
    pub(crate) seat: SeatId,
    pub(crate) device: InputDeviceId,
    pub(crate) event: &'a InputEvent,
    pub(crate) target: Option<NodeId>,
    pub(crate) capture_token_before: Option<TransactionId>,
    pub(crate) gesture_before: Option<GestureId>,
    pub(crate) composing: bool,
    pub(crate) cleanup_only: bool,
}

impl PointerRoute<'_> {
    fn pointer_contact(self) -> Option<PointerContact> {
        Some((self.device, self.event.pointer_id()?))
    }
}

/// The seat, contact and retained owner admitted for one primary press.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PointerLease {
    pub(crate) surface: NodeId,
    seat_stamp: SeatStamp,
    pub(crate) contact: PointerContact,
    pub(crate) owner: OccupantId,
    pub(crate) capture_token: Option<TransactionId>,
    pub(crate) gesture: Option<GestureId>,
}

impl PointerLease {
    pub(crate) fn new(tree: &UiTree, input: PointerRoute<'_>, owner: NodeId) -> Option<Self> {
        let (device, pointer) = input.pointer_contact()?;
        let lease = Self {
            surface: input.surface,
            seat_stamp: tree.seat_stamp(input.seat),
            contact: (device, pointer),
            owner: tree.occupant_id(owner)?,
            capture_token: None,
            gesture: tree.pointer_gesture_for_device(
                input.surface,
                device,
                pointer,
                PointerButton::Primary,
            ),
        };
        lease.is_live(tree).then_some(lease)
    }

    pub(crate) fn seat(self) -> SeatId {
        self.seat_stamp.seat
    }

    pub(crate) fn device(self) -> InputDeviceId {
        self.contact.0
    }

    pub(crate) fn pointer(self) -> PointerId {
        self.contact.1
    }

    pub(crate) fn matches_input(self, input: PointerRoute<'_>) -> bool {
        self.surface == input.surface
            && self.seat() == input.seat
            && input.pointer_contact() == Some(self.contact)
    }

    pub(crate) fn matches_cancel(self, input: PointerRoute<'_>) -> bool {
        self.surface == input.surface
            && match input.event {
                InputEvent::WindowFocus(false) => true,
                InputEvent::Cancel { seat, .. } => *seat == self.seat(),
                InputEvent::KeyDown { stroke, .. } => {
                    input.seat == self.seat()
                        && stroke.key == KeyCode::Escape
                        && !stroke.modifiers.shortcut()
                        && !input.composing
                }
                InputEvent::PointerCancel { .. } | InputEvent::PointerLeave { .. } => {
                    input.pointer_contact() == Some(self.contact)
                }
                _ => false,
            }
    }

    pub(crate) fn is_live(self, tree: &UiTree) -> bool {
        self.owner.is_live_in(tree)
            && tree.is_seat_stamp_live(self.seat_stamp)
            && tree.pointer_device_seat(self.device()) == self.seat()
            && tree.window_has_focus(self.surface)
            && tree.interaction_root(self.owner.node) == self.surface
            && tree.can_interact_for_seat(
                self.surface,
                self.seat(),
                self.owner.node,
                Interaction::Edit,
            )
    }

    pub(crate) fn has_capture(self, tree: &UiTree) -> bool {
        self.has_capture_at(tree, self.owner)
    }

    /// A pending candidate uses the implicit capture at its original hit.
    pub(crate) fn has_capture_at(self, tree: &UiTree, owner: OccupantId) -> bool {
        owner.is_live_in(tree)
            && tree
                .pointer_capture_for_device(self.device(), self.pointer())
                .is_some_and(|capture| {
                    capture.target == owner.node && capture.button == PointerButton::Primary
                })
            && tree.controller_capture_token_for_device(self.device(), self.pointer())
                == self.capture_token
            && (self.capture_token.is_some()
                || self.gesture.is_some_and(|gesture| {
                    tree.pointer_gesture_for_device(
                        self.surface,
                        self.device(),
                        self.pointer(),
                        PointerButton::Primary,
                    ) == Some(gesture)
                }))
    }

    /// Matches the capture that Core removed while routing this release.
    pub(crate) fn accepts_release(
        self,
        input: PointerRoute<'_>,
        capture: Option<PointerCapture>,
        target: NodeId,
    ) -> bool {
        !input.cleanup_only
            && self.matches_input(input)
            && matches!(
                input.event,
                InputEvent::PointerUp {
                    button: PointerButton::Primary,
                    ..
                }
            )
            && input.target == Some(target)
            && capture.is_some_and(|capture| {
                capture.id == self.pointer()
                    && capture.target == target
                    && capture.button == PointerButton::Primary
            })
            && input.capture_token_before == self.capture_token
            && (self.capture_token.is_some()
                || self.gesture.is_some() && input.gesture_before == self.gesture)
    }

    pub(crate) fn register_axis_drag(
        self,
        runtime: &BaseRuntime,
        tree: &mut UiTree,
        control: ControlId,
        axis: DragAxis,
        options: AxisDragOptions,
    ) -> Option<ArenaCandidateId> {
        let gesture = self.gesture?;
        let candidate = runtime
            .register_control_gesture(
                tree,
                gesture,
                control,
                self.owner.node,
                GestureSpec::AxisDrag {
                    axis,
                    slop: tree.gesture_slop(self.pointer()),
                },
                false,
            )
            .ok()?;
        if tree.configure_axis_drag(gesture, candidate, options) {
            Some(candidate)
        } else {
            tree.cancel_gesture_candidate(gesture, candidate);
            None
        }
    }

    pub(crate) fn candidate_state(
        self,
        tree: &UiTree,
        candidate: ArenaCandidateId,
    ) -> Option<CandidateState> {
        tree.gesture_arena()
            .candidate_state(self.gesture?, candidate)
    }

    pub(crate) fn ended_as_winner(self, tree: &UiTree, candidate: ArenaCandidateId) -> bool {
        self.gesture
            .and_then(|gesture| tree.gesture_arena().sequence(gesture))
            .is_some_and(|sequence| {
                sequence.phase == SequencePhase::Ended && sequence.winner == Some(candidate)
            })
    }

    pub(crate) fn cancel_candidate(self, tree: &mut UiTree, candidate: ArenaCandidateId) {
        if let Some(gesture) = self.gesture {
            tree.cancel_gesture_candidate(gesture, candidate);
        }
    }

    pub(crate) fn claim(&mut self, tree: &mut UiTree, candidate: Option<ArenaCandidateId>) -> bool {
        let spec = PointerCapture {
            id: self.pointer(),
            target: self.owner.node,
            button: PointerButton::Primary,
            pointer_lock: false,
            cancel_on_escape: true,
        };
        let cursor = PointerLockCursor::Visible;
        let captured = if let Some(candidate) = candidate {
            self.gesture.is_some_and(|gesture| {
                tree.capture_gesture_edit_pointer(gesture, candidate, spec, cursor)
            })
        } else {
            self.gesture = None;
            tree.capture_controller_edit_pointer_for_device(self.device(), spec, cursor)
        };
        if captured {
            self.capture_token =
                tree.controller_capture_token_for_device(self.device(), self.pointer());
        }
        captured
    }

    /// A pending gesture borrows the press capture. Only a token issued to this lease can release it.
    pub(crate) fn release(self, tree: &mut UiTree) {
        if self.capture_token.is_some() && self.has_capture(tree) {
            let _ = tree.release_pointer_capture_for_device(
                self.device(),
                self.pointer(),
                self.owner.node,
            );
        }
    }
}
