//! Opt-in read-only inspection of retained runtime state.

use crate::{NodeId, UiTree};
use fret_render::BorderWidths;
use serde::{Deserialize, Serialize};

/// The work that can wake an on-demand surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeSourceKind {
    Animation,
    RepeatingAnimation,
    Transition,
    LayoutTransition,
    Entrance,
    Exit,
    TooltipTimer,
    ShortcutTimer,
    SafeCorridorTimer,
    EdgeScroll,
    ScrollMotion,
    Gamepad,
    TextEffect,
    TextSelectionScroll,
    CaretBlink,
    PendingLayout,
    ExternalFrameRequest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct WakeSource {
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
