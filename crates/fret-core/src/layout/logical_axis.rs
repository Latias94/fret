//! Direction conversions for logical control navigation and scrolling.

use crate::{NavDirection, NodeId, UiTree, semantics::Orientation};

/// Resolves whether `node` currently lays out inline content right-to-left.
pub fn is_rtl(tree: &UiTree, node: NodeId) -> bool {
    tree.resolved_layout_direction(node).is_rtl()
}

/// Maps physical inline arrow keys onto logical forward (`+1`) / backward (`-1`) steps.
pub fn inline_step(direction: NavDirection, rtl: bool) -> Option<i8> {
    let physical = match direction {
        NavDirection::Right => 1,
        NavDirection::Left => -1,
        NavDirection::Up
        | NavDirection::Down
        | NavDirection::UpLeft
        | NavDirection::UpRight
        | NavDirection::DownLeft
        | NavDirection::DownRight => return None,
    };
    Some(physical * inline_sign(rtl))
}

/// Reports whether `direction` moves logically forward along the inline axis.
pub fn is_inline_forward(direction: NavDirection, rtl: bool) -> bool {
    inline_step(direction, rtl) == Some(1)
}

/// Maps physical arrow keys along `orientation` onto logical forward (`+1`) / backward (`-1`) steps.
pub fn axis_step(orientation: Orientation, direction: NavDirection, rtl: bool) -> Option<i8> {
    match orientation {
        Orientation::Horizontal => inline_step(direction, rtl),
        Orientation::Vertical => match direction {
            NavDirection::Down => Some(1),
            NavDirection::Up => Some(-1),
            NavDirection::Left
            | NavDirection::Right
            | NavDirection::UpLeft
            | NavDirection::UpRight
            | NavDirection::DownLeft
            | NavDirection::DownRight => None,
        },
    }
}

/// Returns whether a horizontal logical axis runs physically right-to-left.
pub fn horizontal_reversed(orientation: Orientation, rtl: bool) -> bool {
    orientation == Orientation::Horizontal && rtl
}

/// Returns the physical-to-logical sign multiplier (`-1.0` for horizontal RTL, `+1.0` otherwise).
pub fn drag_sign(orientation: Orientation, rtl: bool) -> f32 {
    f32::from(inline_sign(horizontal_reversed(orientation, rtl)))
}

/// Returns whether numeric tracks increase toward the start coordinate (vertical bottom-up or horizontal RTL).
pub fn track_reversed(orientation: Orientation, rtl: bool) -> bool {
    orientation == Orientation::Vertical || rtl
}

fn inline_sign(rtl: bool) -> i8 {
    if rtl { -1 } else { 1 }
}
