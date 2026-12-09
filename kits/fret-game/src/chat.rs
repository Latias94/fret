//! Chat visibility and the HUD stack entry for interactive chat.

use fret_core::{NodeId, OccupantId, PointerFilter, SeatId, UiTree};

use crate::seconds;
use crate::stack::{ActivatableStack, InputRoutePolicy, StackError, set_pointer_filter};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChatTiming {
    pub hold_seconds: f32,
    pub fade_in_seconds: f32,
    pub fade_out_seconds: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChatProjection {
    pub opacity: f32,
    /// Interactive chat stays open beneath another layer, which then owns routing.
    pub open: bool,
    pub pointer_filter: PointerFilter,
}

/// Drives chat opacity and pointer participation. The host or skin admits the composer
/// while the chat is open and routes focus through Core.
#[derive(Debug)]
pub struct ChatOverlay {
    root: OccupantId,
    hold_seconds: f64,
    fade_in_seconds: f64,
    fade_out_seconds: f64,
    hold_remaining: f64,
    opacity: f64,
}

impl ChatOverlay {
    pub fn new(
        tree: &mut UiTree,
        stack: &ActivatableStack,
        root: NodeId,
        timing: ChatTiming,
    ) -> Result<Self, StackError> {
        let root = tree.occupant_id(root).ok_or(StackError::InvalidLayer)?;
        stack.check_layer(tree, root)?;
        if stack.has_layer_any_seat(tree, root) {
            return Err(StackError::LayerAlreadyOpen);
        }
        set_pointer_filter(tree, root, PointerFilter::IgnoreTree);
        Ok(Self {
            root,
            hold_seconds: f64::from(seconds(timing.hold_seconds)),
            fade_in_seconds: f64::from(seconds(timing.fade_in_seconds)),
            fade_out_seconds: f64::from(seconds(timing.fade_out_seconds)),
            hold_remaining: 0.0,
            opacity: 0.0,
        })
    }

    /// Renews passive visibility from the current opacity.
    pub fn notify_message(&mut self) {
        self.hold_remaining = self.hold_seconds;
        if self.hold_remaining > 0.0 && self.fade_in_seconds == 0.0 {
            self.opacity = 1.0;
        }
    }

    /// Enables interactive chat or removes its own layer, including while covered.
    pub fn set_open(
        &mut self,
        tree: &mut UiTree,
        stack: &mut ActivatableStack,
        open: bool,
    ) -> Result<bool, StackError> {
        self.set_open_for_seat(tree, stack, SeatId::PRIMARY, open)
    }

    /// Enables or removes interactive chat for one split-screen seat on this shared chat root.
    ///
    /// Hosts that want independent per-seat opacity and timers should bind separate
    /// `ChatOverlay` instances to distinct retained nodes.
    pub fn set_open_for_seat(
        &mut self,
        tree: &mut UiTree,
        stack: &mut ActivatableStack,
        seat: SeatId,
        open: bool,
    ) -> Result<bool, StackError> {
        stack.refresh(tree)?;
        let changed = if open {
            if stack.has_pointer_layer_for_seat(seat, self.root) {
                return Ok(false);
            }
            stack.push_layer_for_seat(
                tree,
                seat,
                self.root,
                InputRoutePolicy::UI_ONLY,
                Some(PointerFilter::Pass),
            )?;
            true
        } else {
            stack.remove_pointer_layer_for_seat(tree, seat, self.root)
        };
        self.tick(stack, 0.0);
        Ok(changed)
    }

    /// Advances the shared passive hold and fade once per frame in seconds.
    ///
    /// The overlay stays visible whenever any split-screen seat has it open, including while
    /// covered by a higher layer.
    pub fn tick(&mut self, stack: &ActivatableStack, dt: f32) {
        let dt = f64::from(seconds(dt));
        let held = dt.min(self.hold_remaining);
        self.hold_remaining -= held;
        if stack.has_pointer_layer_any_seat(self.root) {
            self.fade_in(dt);
        } else {
            if held > 0.0 || self.hold_remaining > 0.0 {
                self.fade_in(held);
            }
            if self.hold_remaining == 0.0 {
                let fade = self.fade_out_seconds;
                self.opacity = if fade == 0.0 {
                    0.0
                } else {
                    (self.opacity - (dt - held) / fade).max(0.0)
                };
            }
        }
    }

    pub fn project(&self, stack: &ActivatableStack) -> ChatProjection {
        self.project_for_seat(stack, SeatId::PRIMARY)
    }

    /// Projects chat participation for one split-screen seat.
    pub fn project_for_seat(&self, stack: &ActivatableStack, seat: SeatId) -> ChatProjection {
        let open = stack.has_pointer_layer_for_seat(seat, self.root);
        ChatProjection {
            opacity: self.opacity as f32,
            open,
            pointer_filter: if open && stack.active_node_for_seat(seat) == self.root.node {
                PointerFilter::Pass
            } else {
                PointerFilter::IgnoreTree
            },
        }
    }

    fn fade_in(&mut self, dt: f64) {
        let fade = self.fade_in_seconds;
        self.opacity = if fade == 0.0 {
            1.0
        } else {
            (self.opacity + dt / fade).min(1.0)
        };
    }
}
