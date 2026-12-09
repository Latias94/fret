use fret_core::{
    NavDirection, NodeId, UiTree,
    layout::{Direction, LayoutDirection},
    semantics::Orientation,
};

/// Resolves whether `node` currently lays out inline content right-to-left.
#[allow(dead_code)]
pub(crate) fn is_rtl(tree: &UiTree, node: NodeId) -> bool {
    std::iter::successors(Some(node), |&node| tree.parent(node))
        .filter_map(|node| tree.style(node))
        .find_map(|style| match style.direction {
            LayoutDirection::Ltr => Some(false),
            LayoutDirection::Rtl => Some(true),
            LayoutDirection::Inherit => None,
        })
        .unwrap_or_else(|| tree.root_direction() == Direction::Rtl)
}

/// Maps physical inline arrow keys onto logical forward (`+1`) / backward (`-1`) steps.
#[allow(dead_code)]
pub(crate) fn inline_step(direction: NavDirection, rtl: bool) -> Option<i8> {
    match direction {
        NavDirection::Right => Some(if rtl { -1 } else { 1 }),
        NavDirection::Left => Some(if rtl { 1 } else { -1 }),
        NavDirection::Up
        | NavDirection::Down
        | NavDirection::UpLeft
        | NavDirection::UpRight
        | NavDirection::DownLeft
        | NavDirection::DownRight => None,
    }
}

/// Reports whether `direction` moves logically forward along the inline axis.
#[allow(dead_code)]
pub(crate) fn is_inline_forward(direction: NavDirection, rtl: bool) -> bool {
    inline_step(direction, rtl) == Some(1)
}

/// Maps physical arrow keys along `orientation` onto logical forward (`+1`) / backward (`-1`) steps.
#[allow(dead_code)]
pub(crate) fn axis_step(
    orientation: Orientation,
    direction: NavDirection,
    rtl: bool,
) -> Option<i8> {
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
#[allow(dead_code)]
pub(crate) fn horizontal_reversed(orientation: Orientation, rtl: bool) -> bool {
    orientation == Orientation::Horizontal && rtl
}

/// Returns the physical-to-logical sign multiplier (`-1.0` for horizontal RTL, `+1.0` otherwise).
#[allow(dead_code)]
pub(crate) fn drag_sign(orientation: Orientation, rtl: bool) -> f32 {
    if horizontal_reversed(orientation, rtl) {
        -1.0
    } else {
        1.0
    }
}

/// Returns whether numeric tracks increase toward the start coordinate (vertical bottom-up or horizontal RTL).
#[allow(dead_code)]
pub(crate) fn track_reversed(orientation: Orientation, rtl: bool) -> bool {
    orientation == Orientation::Vertical || rtl
}
