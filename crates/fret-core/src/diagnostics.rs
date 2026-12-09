//! Opt-in read-only inspection of retained runtime state.

use crate::{NodeId, UiTree};
use fret_render::BorderWidths;
use serde::{Deserialize, Serialize};

/// The work that can wake an on-demand surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeSourceKind {
    /// Active finite animation playback.
    Animation,
    /// Animation that continues across iterations.
    RepeatingAnimation,
    /// An animated change to an authored property.
    Transition,
    /// Layout transition sampled as visual motion.
    LayoutTransition,
    /// An entering node's presence transition.
    Entrance,
    /// An exiting node's presence transition.
    Exit,
    /// Pending tooltip opening deadline.
    TooltipTimer,
    /// Pending multi-stroke shortcut deadline.
    ShortcutTimer,
    /// Pending deadline for submenu hover routing.
    SafeCorridorTimer,
    /// Scroll driven by a pointer near a scroll viewport edge.
    EdgeScroll,
    /// Momentum, smooth scrolling, or overscroll motion.
    ScrollMotion,
    /// Held gamepad navigation or pending analog input.
    Gamepad,
    /// Clocked motion or coloring of shaped text.
    TextEffect,
    /// Autoscroll while a text selection extends outside its viewport.
    TextSelectionScroll,
    /// Scheduled visibility changes of the text caret.
    CaretBlink,
    /// Layout work awaiting a frame for the surface.
    PendingLayout,
    /// A caller explicitly requested another paint frame.
    ExternalFrameRequest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
/// One observed producer of redraw or deadline demand.
pub struct WakeSource {
    /// Category of the retained work.
    pub kind: WakeSourceKind,
    /// Surface-wide and tree-wide scheduler signals may have no exposed owner.
    pub node: Option<NodeId>,
}

impl UiTree {
    /// Returns the resolved edge widths used for a node's painted border.
    pub fn inspect_paint_border_widths(&self, node: NodeId) -> Option<BorderWidths> {
        self.kind(node)?;
        Some(
            self.styles
                .painted_border(node, self.layout.direction(node)),
        )
    }
}
